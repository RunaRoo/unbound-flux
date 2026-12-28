use super::{
    repository::{RustWorldMetadata, RustWorldRepository},
    sector::{CompactSector, DenseTile},
    types::{
        ProtectionMutationResult, TileProtectionInfo, WorldBackend, WorldInfo,
        WorldMutationResult, WeatherState, WorldPerformanceStats, WorldStats, WorldStorageStats, WorldTopology,
    },
};
use crate::{
    assets::star_json::StarJsonExt,
    config::FluxConfig,
    entity::{
        EntityArenaStats, EntityBroadcast, EntityCreate, EntityDamageResult, EntityDestroy, EntityHandle,
        EntityInteractionAction, EntityRuntimeStats, EntityType, EntityUpdateSet,
    },
    game::{SectorPos, TilePos, Vec2, WorldGeometry, WorldId, WORLD_SECTOR_SIZE},
    gameplay_lua::WorldGameplayLuaFactory,
    item::{ContainerService, CraftingService, ItemDropService, ItemDropState, ObjectPlacementOrientation, ObjectService, PlayerInventoryService},
    network::{protocol::PacketGroup, rust_world},
    root::RustRoot,
    worldgen::WorldGenerationManifest,
    world::{
        actor::WorldActor,
        kernel::WorldEvent,
        tile_modification::{CollectLiquid, ModifyTileList, PositionedTileModification},
        tile_protocol::{self, DamageTileGroup},
    },
};
use anyhow::{bail, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};

#[derive(Debug, Clone)]
pub struct RustWorldClientSnapshot {
    pub info: WorldInfo,
    pub primary_biome: String,
    pub generation: Option<WorldGenerationManifest>,
    pub weather_net_state: Vec<u8>,
    /// Sky state of a World whose Sky has flown (ship flight).
    pub sky_net_state: Option<Vec<u8>>,
    /// Kernel World properties (WorldStartPacket::worldProperties).
    pub world_properties: std::sync::Arc<BTreeMap<String, serde_json::Value>>,
    pub dungeon_gravity: BTreeMap<u16, f32>,
    pub dungeon_breathable: BTreeMap<u16, bool>,
    pub sectors: Vec<CompactSector>,
    /// WorldStartPacket::playerStart when it differs from the World spawn
    /// (SpawnTargetPosition, e.g. the Player's revive warp).
    pub player_start: Option<[f32; 2]>,
}

const INITIAL_TERRAIN_RADIUS_X: i32 = 3;
const INITIAL_TERRAIN_RADIUS_Y: i32 = 2;

#[derive(Debug, Clone)]
pub struct WorldPacketBroadcast {
    pub world: String,
    pub recipients: Vec<u64>,
    pub packets: Vec<PacketGroup>,
}

/// Rust-only World authority router.
///
/// The default Flux runtime owns login, World routing, storage, ticking and
/// entity lifecycle in Rust. Every loadable World in this service is actor-owned
/// Rust state. Optional legacy modules are compiled only for explicit reference
/// or compatibility builds and are never an automatic fallback.
#[derive(Clone)]
pub struct W2Services {
    root: Arc<RustRoot>,
    writeback: Arc<crate::world::writeback::WriteBackStore>,
    repository: Arc<RustWorldRepository>,
    inventories: Arc<PlayerInventoryService>,
    crafting: Arc<CraftingService>,
    item_drops: Arc<RwLock<BTreeMap<String, Arc<ItemDropService>>>>,
    containers: Arc<RwLock<BTreeMap<String, Arc<ContainerService>>>>,
    objects: Arc<RwLock<BTreeMap<String, Arc<ObjectService>>>>,
    rust_worlds: Arc<RwLock<BTreeMap<String, Arc<WorldActor>>>>,
    connection_worlds: Arc<RwLock<BTreeMap<u64, String>>>,
    sector_cache_limit: usize,
    command_queue_capacity: usize,
    engine_config: crate::config::EngineConfig,
    metrics_api: crate::api::metrics::MetricsApi,
    window_monitoring_border: i32,
    gameplay_lua: Option<Arc<WorldGameplayLuaFactory>>,
    provider: Option<Arc<crate::world::provider::ProviderRuntimeHandle>>,
    instances: Arc<super::instances::InstanceRegistry>,
}

impl W2Services {
    pub fn set_session_authority(&self,sessions:crate::session::SessionHub)->Result<()> {
        if let Some(native)=&self.provider {native.set_sessions(sessions)?;} Ok(())
    }
    pub fn initialize(
        config: &FluxConfig,
        root: Arc<RustRoot>,
        inventories: Arc<PlayerInventoryService>,
        crafting: Arc<CraftingService>,
        metrics_api: crate::api::metrics::MetricsApi,
        gameplay_lua: Option<Arc<WorldGameplayLuaFactory>>,
    ) -> Result<Self> {
        let provider = crate::world::provider::ProviderRuntimeHandle::load_if_enabled(&config.provider)?;
        tracing::info!(native_library_loaded = provider.is_some(), world_authority = "rust", "Flux gameplay provider resolved");
        let ram_bytes = config.storage.ram_bytes()?;
        let capacity = if ram_bytes > 0 { ram_bytes } else { config.storage.writeback_buffer_mb * 1024 * 1024 };
        let interval = if ram_bytes > 0 { config.storage.ram_checkpoint_seconds } else { config.storage.checkpoint_seconds };
        let writeback = crate::world::writeback::WriteBackStore::new(capacity, ram_bytes > 0, std::time::Duration::from_secs(interval))?;
        writeback.set_durability(config.storage.durability()?);
        crate::world::packed::set_level(config.storage.world_compression()?);
        inventories.set_writeback(writeback.clone())?;
        if let Some(native)=&provider {
            native.set_lifecycle(crate::world::player_lifecycle::LifecycleStore::new(inventories.clone(),writeback.clone()))?;
        }
        tracing::info!(capacity_bytes = capacity, ram_storage = ram_bytes > 0, checkpoint_seconds = interval, durability = %config.storage.durability, "bounded persistence configured");
        let repository = Arc::new(RustWorldRepository::new(
            &config.worlds.directory,
        )?.with_writeback(writeback.clone()));
        // UniverseServer creates no World at startup; every World is created on
        // demand (UniverseServer::instanceWorldPromise / celestialWorldPromise /
        // shipWorldPromise). Flux therefore has no startup development World.
        //
        // Vanilla reads /instance_worlds.config from the immutable assets inside
        // instanceWorldPromise and an asset error fails the warp. Flux reads it
        // once here; a broken config or patch is a startup error instead of
        // silently disabling every instance World.
        let instance_config = Some(root.assets().read_json("/instance_worlds.config")
            .context("read /instance_worlds.config (instance World definitions)")?);
        let client_config = root
            .assets()
            .read_json("/client.config")
            .context("read /client.config for World monitoring policy")?;
        let window_monitoring_border = client_config
            .get("windowMonitoringBorder")
            .context("/client.config.windowMonitoringBorder is required")?
            .star_i32()
            .context("parse /client.config.windowMonitoringBorder")?;
        if window_monitoring_border < 0 {
            bail!("/client.config.windowMonitoringBorder cannot be negative");
        }
        tracing::info!(
            stored_worlds = repository.list_worlds().map(|worlds| worlds.len()).unwrap_or(0),
            authority = "rust",
            "Rust World repository ready (Worlds are created on demand)"
        );
        Ok(Self {
            writeback,
            root,
            repository,
            inventories,
            crafting,
            item_drops: Arc::new(RwLock::new(BTreeMap::new())),
            containers: Arc::new(RwLock::new(BTreeMap::new())),
            objects: Arc::new(RwLock::new(BTreeMap::new())),
            rust_worlds: Arc::new(RwLock::new(BTreeMap::new())),
            connection_worlds: Arc::new(RwLock::new(BTreeMap::new())),
            sector_cache_limit: config.worlds.sector_cache,
            command_queue_capacity: config.worlds.command_queue,
            engine_config: crate::config::EngineConfig { native_monsters: provider.is_some(), storage_stage_interval_millis: config.storage.stage_interval_millis, ..config.engine.clone() },
            metrics_api,
            window_monitoring_border,
            gameplay_lua,
            provider,
            instances: Arc::new(super::instances::InstanceRegistry::load(
                std::path::PathBuf::from(&config.filesystem.universe_directory),
                instance_config,
            )),
        })
    }

    /// Background UniverseServer housekeeping: stop idle worlds and expire
    /// temporary ones (every 30 s).
    pub fn spawn_instance_housekeeping(&self) {
        let services = self.clone();
        let _ = std::thread::Builder::new().name("flux-instances".into()).spawn(move || {
            let mut seconds = 0u64;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                seconds += 1;
                // UniverseServer::processUniverseFlags (every loop).
                if let Err(error) = services.process_universe_flag_actions() {
                    tracing::warn!(error = %format!("{error:#}"), "universe flag actions failed");
                }
                if seconds % 30 == 0 {
                    tracing::debug!(live_heap_mb = crate::diagnostics::heap::live_bytes() / (1024 * 1024),
                        loaded_worlds = services.loaded_world_keys().map(|k| k.len()).unwrap_or(0), "memory");
                    if let Err(error) = services.instance_housekeeping(&[]) {
                        tracing::warn!(error = %format!("{error:#}"), "instance world housekeeping failed");
                    }
                }
            }
        });
    }

    pub(crate) fn repository(&self) -> &Arc<RustWorldRepository> { &self.repository }
    pub(crate) fn instances(&self) -> &Arc<super::instances::InstanceRegistry> { &self.instances }
    pub(crate) fn engine_config(&self) -> &crate::config::EngineConfig { &self.engine_config }

    pub fn is_world_loaded(&self, world: &str) -> Result<bool> {
        Ok(self.loaded_actor(&canonical_world_key(world)?)?.is_some())
    }

    pub fn loaded_world_keys(&self) -> Result<Vec<String>> {
        Ok(self.rust_worlds.read().map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?.keys().cloned().collect())
    }

    /// Run a cold-path closure on the World owner (loads the World).
    pub fn execute_on_world<T: Send + 'static>(
        &self,
        world: &str,
        action: impl FnOnce(&mut crate::world::runtime::RustWorldRuntime) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.actor_for(&canonical_world_key(world)?)?.execute(action)
    }

    /// Stop an idle World: flush, shut the actor down and drop its services
    /// (they reload from storage next time).
    pub fn unload_world(&self, world: &str) -> Result<()> {
        let world = canonical_world_key(world)?;
        let Some(actor) = self.loaded_actor(&world)? else { return Ok(()); };
        if let Some(service) = self.item_drops.read().map_err(|_| anyhow::anyhow!("ItemDrop service registry poisoned"))?.get(&world) { service.flush()?; }
        if let Some(service) = self.containers.read().map_err(|_| anyhow::anyhow!("Container service registry poisoned"))?.get(&world) { service.flush()?; }
        if let Some(service) = self.objects.read().map_err(|_| anyhow::anyhow!("Object service registry poisoned"))?.get(&world) { service.flush()?; }
        actor.shutdown().with_context(|| format!("stop idle World '{world}'"))?;
        self.rust_worlds.write().map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?.remove(&world);
        self.item_drops.write().map_err(|_| anyhow::anyhow!("ItemDrop service registry poisoned"))?.remove(&world);
        self.containers.write().map_err(|_| anyhow::anyhow!("Container service registry poisoned"))?.remove(&world);
        self.objects.write().map_err(|_| anyhow::anyhow!("Object service registry poisoned"))?.remove(&world);
        Ok(())
    }

    pub fn root(&self) -> &Arc<RustRoot> { &self.root }
    /// Whether `world` is a stored Rust World (revive warp validity).
    pub fn world_exists(&self, world: &str) -> bool {
        canonical_world_key(world).is_ok_and(|key| self.repository.exists(&key))
    }
    pub fn inventories(&self) -> &Arc<PlayerInventoryService> { &self.inventories }
    pub fn crafting(&self) -> &Arc<CraftingService> { &self.crafting }

    pub fn item_drops(&self, world: &str) -> Result<Arc<ItemDropService>> {
        let world = canonical_world_key(world)?;
        if !self.repository.exists(&world) { bail!("World '{world}' is not Rust-owned"); }
        if let Some(service) = self.item_drops.read()
            .map_err(|_| anyhow::anyhow!("ItemDrop service registry poisoned"))?.get(&world).cloned()
        {
            return Ok(service);
        }
        let mut registry = self.item_drops.write()
            .map_err(|_| anyhow::anyhow!("ItemDrop service registry poisoned"))?;
        if let Some(service) = registry.get(&world) { return Ok(service.clone()); }
        let path = self.repository.runtime_directory(&world).join("ItemDrops.json");
        let service = Arc::new(ItemDropService::new_with_writeback(
            self.root.assets().as_ref(), self.root.items().clone(), self.inventories.clone(), path,
            Some(self.writeback.clone()),
        )?);
        Ok(registry.entry(world).or_insert_with(|| service.clone()).clone())
    }

    pub fn containers(&self, world: &str) -> Result<Arc<ContainerService>> {
        let world = canonical_world_key(world)?;
        if !self.repository.exists(&world) { bail!("World '{world}' is not Rust-owned"); }
        if let Some(service) = self.containers.read()
            .map_err(|_| anyhow::anyhow!("Container service registry poisoned"))?.get(&world).cloned()
        {
            return Ok(service);
        }
        let mut registry = self.containers.write()
            .map_err(|_| anyhow::anyhow!("Container service registry poisoned"))?;
        if let Some(service) = registry.get(&world) { return Ok(service.clone()); }
        let path = self.repository.runtime_directory(&world).join("Containers.json");
        let service = Arc::new(ContainerService::new_with_writeback(
            self.root.items().clone(), self.root.treasure().clone(), self.inventories.clone(), path,
            Some(self.writeback.clone()),
        )?);
        Ok(registry.entry(world).or_insert_with(|| service.clone()).clone())
    }

    pub fn objects(&self, world: &str) -> Result<Arc<ObjectService>> {
        let world = canonical_world_key(world)?;
        if !self.repository.exists(&world) { bail!("World '{world}' is not Rust-owned"); }
        if let Some(service) = self.objects.read()
            .map_err(|_| anyhow::anyhow!("Object service registry poisoned"))?.get(&world).cloned()
        {
            return Ok(service);
        }
        let mut registry = self.objects.write()
            .map_err(|_| anyhow::anyhow!("Object service registry poisoned"))?;
        if let Some(service) = registry.get(&world) { return Ok(service.clone()); }
        let path = self.repository.runtime_directory(&world).join("Objects.json");
        let service = Arc::new(ObjectService::new_with_writeback(
            self.root.object_database().clone(), self.root.treasure().clone(), self.root.gameplay().clone(), self.root.assets().clone(), path,
            Some(self.writeback.clone()),
        )?);
        Ok(registry.entry(world).or_insert_with(|| service.clone()).clone())
    }
    pub fn window_monitoring_border(&self) -> i32 { self.window_monitoring_border }
    /// `engine.enable_pvp`: false makes the whole server peaceful (no PvP).
    pub fn enable_pvp(&self) -> bool { self.engine_config.enable_pvp }
    /// Stats of every running World (console status, GUI metrics). There is
    /// no privileged default World: Vanilla's UniverseServer has none.
    pub fn loaded_world_stats(&self) -> Result<Vec<WorldStats>> {
        let mut stats = Vec::new();
        for world in self.loaded_world_keys()? {
            // A World may stop between listing and querying.
            if let Ok(value) = self.world_stats(&world) { stats.push(value); }
        }
        Ok(stats)
    }

    /// Keys of every stored World.
    pub fn stored_world_keys(&self) -> Result<Vec<String>> {
        Ok(self.repository.list_worlds()?.into_iter().map(|metadata| metadata.world_key).collect())
    }

    pub fn generation_manifest(&self, world: &str) -> Result<Option<WorldGenerationManifest>> {
        let world = canonical_world_key(world)?;
        if !self.repository.exists(&world) {
            bail!("World '{world}' is not Rust-owned");
        }
        self.repository.load_generation_manifest(&world)
    }

    pub fn client_snapshot(&self, world: &str) -> Result<RustWorldClientSnapshot> {
        self.client_snapshot_at(world, None)
    }

    /// Load a World's actor and wait until it answers, so a warp's
    /// connection writer never blocks on a first load.
    pub fn preload_world(&self, world: &str) -> Result<()> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?;
        self.world_step_snapshot(&world)?;
        Ok(())
    }

    pub fn client_snapshot_at(&self, world: &str, player_start: Option<[f32; 2]>) -> Result<RustWorldClientSnapshot> {
        self.actor_for(&canonical_world_key(world)?)?.client_snapshot(player_start)
    }

    pub fn attach_client(&self, world: &str, connection_id: u64) -> Result<EntityBroadcast> {
        let world = canonical_world_key(world)?;
        if !self.repository.exists(&world) {
            bail!("World '{world}' is not Rust-owned");
        }
        let broadcast = self.actor_for(&world)?.attach_client(connection_id)?;
        self.connection_worlds
            .write()
            .map_err(|_| anyhow::anyhow!("connection World registry poisoned"))?
            .insert(connection_id, world);
        Ok(broadcast)
    }

    pub fn detach_client(&self, world: &str, connection_id: u64) -> Result<EntityBroadcast> {
        let world = canonical_world_key(world)?;
        let broadcast = match self.loaded_actor(&world)? {
            Some(actor) => actor.detach_client(connection_id)?,
            None => EntityBroadcast { recipients: Vec::new(), packets: Vec::new() },
        };
        self.connection_worlds
            .write()
            .map_err(|_| anyhow::anyhow!("connection World registry poisoned"))?
            .remove(&connection_id);
        Ok(broadcast)
    }

    pub fn forget_world_route(&self,world:&str,id:u64)->Result<()> {
        let world=canonical_world_key(world)?;
        let mut routes=self.connection_worlds.write().map_err(|_|anyhow::anyhow!("connection World registry poisoned"))?;
        if routes.get(&id)==Some(&world) {routes.remove(&id);}Ok(())
    }
    pub fn drain_entity_packets(
        &self,
        world: &str,
        connection_id: u64,
        maximum_packets: usize,
    ) -> Result<Vec<Arc<PacketGroup>>> {
        let world = canonical_world_key(world)?;
        let Some(actor) = self.loaded_actor(&world)? else {
            return Ok(Vec::new());
        };
        actor.drain_entity_packets(connection_id, maximum_packets)
    }

    pub fn connection_world(&self, connection_id: u64) -> Result<Option<String>> {
        Ok(self.connection_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("connection World registry poisoned"))?
            .get(&connection_id)
            .cloned())
    }

    pub fn spawn_container_object(&self, world: &str, container_id: u64) -> Result<i32> {
        self.actor_for(&canonical_world_key(world)?)?.spawn_container_object(container_id)
    }

    pub fn spawn_placed_container_object(&self, world: &str, container_id: u64) -> Result<i32> {
        self.actor_for(&canonical_world_key(world)?)?.spawn_placed_container_object(container_id)
    }

    pub fn refresh_container(&self, world: &str, container_id: u64) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.refresh_container(container_id)
    }

    pub fn find_valid_object_orientation(
        &self,
        world: &str,
        position: [i32; 2],
        direction_affinity: u8,
        orientations: Vec<ObjectPlacementOrientation>,
    ) -> Result<Option<usize>> {
        self.actor_for(&canonical_world_key(world)?)?
            .find_valid_object_orientation(position, direction_affinity, orientations)
    }

    pub fn spawn_object(&self, world: &str, object_id: u64) -> Result<i32> {
        self.actor_for(&canonical_world_key(world)?)?.spawn_object(object_id)
    }

    pub fn harvest_object(&self, world: &str, entity_id: i32) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.harvest_object(entity_id)
    }

    pub fn interact_object(&self, world: &str, entity_id: i32, source_id: i32, source_position: [f32; 2], interact_position: [f32; 2]) -> Result<Option<EntityInteractionAction>> {
        self.actor_for(&canonical_world_key(world)?)?.interact_object(entity_id, source_id, source_position, interact_position)
    }

    pub fn register_client_entity(
        &self,
        world: &str,
        connection_id: u64,
        create: EntityCreate,
    ) -> Result<EntityBroadcast> {
        self.actor_for(&canonical_world_key(world)?)?
            .register_client_entity(connection_id, create)
    }

    pub fn apply_client_entity_updates(
        &self,
        world: &str,
        connection_id: u64,
        updates: EntityUpdateSet,
    ) -> Result<EntityBroadcast> {
        self.actor_for(&canonical_world_key(world)?)?
            .apply_client_entity_updates(connection_id, updates)
    }

    pub fn destroy_client_entity(
        &self,
        world: &str,
        connection_id: u64,
        destroy: EntityDestroy,
    ) -> Result<EntityBroadcast> {
        self.actor_for(&canonical_world_key(world)?)?
            .destroy_client_entity(connection_id, destroy)
    }

    pub fn entity_stats(&self, world: &str) -> Result<EntityArenaStats> {
        self.actor_for(&canonical_world_key(world)?)?.entity_stats()
    }

    /// Memory/diagnostic read that never activates a cold World merely to
    /// measure it.
    pub fn loaded_entity_stats(&self, world: &str) -> Result<Option<EntityArenaStats>> {
        let world = canonical_world_key(world)?;
        self.loaded_actor(&world)?.map(|actor| actor.entity_stats()).transpose()
    }

    pub fn entity_type(&self, world: &str, entity_id: i32) -> Result<Option<EntityType>> {
        self.actor_for(&canonical_world_key(world)?)?.entity_type(entity_id)
    }

    pub fn server_entity_message(
        &self,
        world: &str,
        connection: u64,
        target: crate::world::tile_protocol::EntityMessageTarget,
        message: String,
        arguments: Vec<serde_json::Value>,
    ) -> Result<Option<std::result::Result<serde_json::Value, String>>> {
        self.actor_for(&canonical_world_key(world)?)?.server_entity_message(connection, target, message, arguments)
    }

    pub fn connect_wire(&self, world: &str, packet: crate::world::wiring::ConnectWire) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.connect_wire(packet)
    }

    pub fn disconnect_all_wires(&self, world: &str, packet: crate::world::wiring::DisconnectAllWires) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.disconnect_all_wires(packet)
    }

    pub fn complete_entity_message(
        &self,
        world: &str,
        request_id: [u8; 16],
        responder: u16,
        result: std::result::Result<serde_json::Value, String>,
    ) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.complete_entity_message(request_id, responder, result)
    }

    pub fn entity_owner(&self, world: &str, entity_id: i32) -> Result<Option<u16>> {
        self.actor_for(&canonical_world_key(world)?)?.entity_owner(entity_id)
    }

    pub fn native_combat(&self, world: &str, operation: u32, payload: serde_json::Value) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.native_combat(operation, payload)
    }

    // --- Non-blocking variants for the network hot path -------------------
    pub async fn set_client_entity_interest_async(&self, world: &str, connection_id: u64, center: Vec2<f32>, radius: f32,
        window: Option<[i32; 4]>, player_entity_id: Option<i32>, combat_protected: bool) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?
            .set_client_entity_interest_async(connection_id, center, radius, window, player_entity_id, combat_protected).await
    }

    pub async fn client_sector_updates_async(&self, world: &str, positions: &[SectorPos], connection_id: u64,
        sectors: std::collections::BTreeSet<SectorPos>) -> Result<Vec<PacketGroup>> {
        let actor = self.actor_for(&canonical_world_key(world)?)?;
        actor.client_sector_updates_async(positions.to_vec(), connection_id, sectors).await
    }

    pub async fn entity_type_async(&self, world: &str, entity_id: i32) -> Result<Option<EntityType>> {
        self.actor_for(&canonical_world_key(world)?)?.entity_type_async(entity_id).await
    }

    pub async fn world_info_async(&self, world: &str) -> Result<WorldInfo> {
        let key = canonical_world_key(world)?;
        if let Some(actor) = self.loaded_actor(&key)? {
            return actor.world_info_async().await;
        }
        self.world_info(world)
    }

    pub async fn modify_tiles_async(&self, world: &str, request: ModifyTileList) -> Result<Vec<PositionedTileModification>> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.modify_tiles_async(request).await
    }

    pub async fn server_entity_message_async(
        &self,
        world: &str,
        connection: u64,
        target: crate::world::tile_protocol::EntityMessageTarget,
        message: String,
        arguments: Vec<serde_json::Value>,
    ) -> Result<Option<std::result::Result<serde_json::Value, String>>> {
        self.actor_for(&canonical_world_key(world)?)?.server_entity_message_async(connection, target, message, arguments).await
    }

    pub async fn apply_client_entity_updates_async(&self, world: &str, connection_id: u64, updates: EntityUpdateSet) -> Result<EntityBroadcast> {
        self.actor_for(&canonical_world_key(world)?)?.apply_client_entity_updates_async(connection_id, updates).await
    }

    /// Player::position of a client in `world`, from the World's mirror.
    pub async fn player_position_async(&self, world: &str, connection_id: u64) -> Result<Option<[f32; 2]>> {
        self.actor_for(&canonical_world_key(world)?)?.player_position_async(connection_id).await
    }

    pub async fn entity_owner_async(&self, world: &str, entity_id: i32) -> Result<Option<u16>> {
        self.actor_for(&canonical_world_key(world)?)?.entity_owner_async(entity_id).await
    }

    pub async fn native_combat_async(&self, world: &str, operation: u32, payload: serde_json::Value) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.native_combat_async(operation, payload).await
    }

    pub async fn server_combat_async(&self, world: &str, input: crate::combat::ServerCombatInput) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.server_combat_async(input).await
    }

    pub async fn is_server_creature_async(&self, world: &str, entity_id: i32) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.is_server_creature_async(entity_id).await
    }

    pub fn server_combat(&self, world: &str, input: crate::combat::ServerCombatInput) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.server_combat(input)
    }

    pub fn is_server_creature(&self, world: &str, entity_id: i32) -> Result<bool> {
        self.actor_for(&canonical_world_key(world)?)?.is_server_creature(entity_id)
    }

    pub fn apply_server_entity_damage(
        &self,
        world: &str,
        entity_id: i32,
        amount: f32,
    ) -> Result<EntityDamageResult> {
        self.actor_for(&canonical_world_key(world)?)?
            .apply_server_entity_damage(entity_id, amount)
    }

    pub fn set_client_entity_interest(
        &self,
        world: &str,
        connection_id: u64,
        center: Vec2<f32>,
        radius: f32,
        window: Option<[i32; 4]>,
        player_entity_id: Option<i32>,
    ) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?
            .set_client_entity_interest(connection_id, center, radius, window, player_entity_id)
    }

    pub fn spawn_monster(
        &self,
        world: &str,
        archetype: &str,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        self.actor_for(&canonical_world_key(world)?)?
            .spawn_monster(archetype, seed, position)
    }

    pub fn spawn_npc(
        &self,
        world: &str,
        archetype: &str,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        self.actor_for(&canonical_world_key(world)?)?
            .spawn_npc(archetype, seed, position)
    }

    pub fn spawn_client_entity(&self, world: &str, spawn: crate::entity::client_spawn::ClientSpawn) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?.spawn_client_entity(spawn)
    }

    pub fn server_entity_stats(&self, world: &str) -> Result<EntityRuntimeStats> {
        self.actor_for(&canonical_world_key(world)?)?.server_entity_stats()
    }

    /// Memory/diagnostic read that leaves unloaded Worlds cold.
    pub fn loaded_server_entity_stats(&self, world: &str) -> Result<Option<EntityRuntimeStats>> {
        let world = canonical_world_key(world)?;
        self.loaded_actor(&world)?.map(|actor| actor.server_entity_stats()).transpose()
    }

    pub fn world_snapshot(&self, world: &str) -> Result<crate::world::kernel::WorldSnapshot> {
        self.actor_for(&canonical_world_key(world)?)?.snapshot()
    }

    pub fn world_property(&self, world: &str, key: &str) -> Result<Option<serde_json::Value>> {
        self.actor_for(&canonical_world_key(world)?)?.property(key)
    }

    /// Effective combat switches of a World (see `combat::WorldCombatPolicy`).
    pub fn world_combat_policy(&self, world: &str) -> Result<crate::combat::WorldCombatPolicy> {
        let actor = self.actor_for(&canonical_world_key(world)?)?;
        Ok(crate::combat::WorldCombatPolicy {
            pvp: actor.property(crate::combat::PROPERTY_PVP)?.and_then(|v| v.as_bool()).unwrap_or(true),
            invincible_players: actor.property(crate::combat::PROPERTY_INVINCIBLE_PLAYERS)?.and_then(|v| v.as_bool()).unwrap_or(false),
            invincible_entities: actor.property(crate::combat::PROPERTY_INVINCIBLE_ENTITIES)?.and_then(|v| v.as_bool()).unwrap_or(false),
        })
    }

    pub fn set_world_property(
        &self,
        world: &str,
        key: impl Into<String>,
        value: serde_json::Value,
    ) -> Result<WorldEvent> {
        self.actor_for(&canonical_world_key(world)?)?.set_property(key, value)
    }

    pub fn remove_world_property(&self, world: &str, key: impl Into<String>) -> Result<Option<WorldEvent>> {
        self.actor_for(&canonical_world_key(world)?)?.remove_property(key)
    }

    pub fn world_step_snapshot(&self, world: &str) -> Result<u64> {
        let world = canonical_world_key(world)?;
        let actor = self.loaded_actor(&world)?.ok_or_else(|| {
            anyhow::anyhow!("Rust World '{world}' is not active")
        })?;
        Ok(actor.world_step_snapshot())
    }

    pub fn create_rust_world(&self, world: &str, width: u32, height: u32) -> Result<WorldInfo> {
        let world_id = WorldId::parse(world).context("parse Rust World id")?;
        if matches!(&world_id, WorldId::Nowhere) {
            bail!("Nowhere cannot be created as a persistent Rust World");
        }
        let world_key = world_id.to_string();
        let metadata = RustWorldMetadata::new(&world_key, WorldGeometry::new(width, height))?;
        self.repository.create_world(&metadata)?;
        let item_drops = self.item_drops(&world_key)?;
        let containers = self.containers(&world_key)?;
        let objects = self.objects(&world_key)?;
        let actor = Arc::new(WorldActor::spawn_persistent_with_services(
            metadata,
            self.repository.clone(),
            self.root.clone(),
            Some(item_drops),
            Some(containers),
            Some(objects),
            self.provider.clone(),
            self.gameplay_lua.clone(),
            self.engine_config.clone(),
            self.sector_cache_limit,
            self.command_queue_capacity,
            Some(self.metrics_api.clone()),
        )?);
        self.rust_worlds
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
            .insert(world_key, actor.clone());
        actor.world_info()
    }

    pub fn list_worlds(&self) -> Result<Vec<WorldInfo>> {
        let mut worlds = Vec::new();
        for metadata in self.repository.list_worlds()? {
            let info = match self.loaded_actor(&metadata.world_key)? {
                Some(actor) => actor.world_info()?,
                None => repository_world_info(
                    &metadata,
                    self.repository.sector_count(&metadata.world_key)?,
                ),
            };
            worlds.push(info);
        }
        worlds.sort_by(|left, right| left.world.cmp(&right.world));
        Ok(worlds)
    }

    pub fn world_info(&self, world: &str) -> Result<WorldInfo> {
        let world = canonical_world_key(world)?;
        if let Some(actor) = self.loaded_actor(&world)? {
            return actor.world_info();
        }
        if !self.repository.exists(&world) {
            bail!("World '{world}' is not Rust-owned");
        }
        let metadata = self.repository.load_metadata(&world)?;
        Ok(repository_world_info(
            &metadata,
            self.repository.sector_count(&world)?,
        ))
    }

    pub fn world_stats(&self, world: &str) -> Result<WorldStats> {
        let world = canonical_world_key(world)?;
        if let Some(actor) = self.loaded_actor(&world)? {
            return Ok(WorldStats {
                info: actor.world_info()?,
                storage: actor.storage_stats()?,
                performance: Some(actor.performance_stats()?),
            });
        }
        if !self.repository.exists(&world) {
            bail!("World '{world}' is not Rust-owned");
        }
        let metadata = self.repository.load_metadata(&world)?;
        let persisted_sectors = self.repository.sector_count(&world)?;
        Ok(WorldStats {
            info: repository_world_info(&metadata, persisted_sectors),
            storage: unloaded_rust_storage_stats(&world, persisted_sectors),
            performance: None,
        })
    }

    pub fn performance_stats(&self, world: &str) -> Result<WorldPerformanceStats> {
        let world = canonical_world_key(world)?;
        let actor = self.loaded_actor(&world)?.ok_or_else(|| {
            anyhow::anyhow!("Rust World '{world}' is stored but not loaded; it has no live tick samples")
        })?;
        actor.performance_stats()
    }

    pub fn set_clock_scale_for_world(&self, world: &str, scale: f32) -> Result<WorldMutationResult> {
        self.actor_for(&canonical_world_key(world)?)?.set_clock_scale(scale)
    }

    pub fn set_spawn_for_world(
        &self,
        world: &str,
        position: Vec2<f32>,
        respawn_in_world: bool,
    ) -> Result<WorldMutationResult> {
        self.actor_for(&canonical_world_key(world)?)?
            .set_spawn(position, respawn_in_world)
    }

    pub fn weather_snapshot_for_world(&self, world: &str) -> Result<crate::world::weather::WeatherSnapshot> {
        self.actor_for(&canonical_world_key(world)?)?.weather_snapshot()
    }

    pub fn set_weather_override_for_world(
        &self,
        world: &str,
        weather: &str,
        duration_ticks: Option<u64>,
    ) -> Result<crate::world::weather::WeatherSnapshot> {
        self.actor_for(&canonical_world_key(world)?)?.set_weather_override(weather, duration_ticks)
    }

    pub fn weather_net_state_for_world(&self, world: &str) -> Result<(u64, Vec<u8>)> {
        self.actor_for(&canonical_world_key(world)?)?.weather_net_state()
    }

    // Compatibility façade retained for the existing plugin namespace. The
    // core server no longer stores a fake string property as weather state.
    pub fn weather_for_world(&self, world: &str) -> Result<WeatherState> {
        let world = canonical_world_key(world)?;
        let state = self.actor_for(&world)?.weather_snapshot()?;
        Ok(WeatherState {
            world,
            weather: state.current.unwrap_or_else(|| "clear".to_owned()),
            locked: state.override_weather.is_some(),
            generation: state.network_revision,
        })
    }

    pub fn set_weather_for_world(&self, world: &str, weather: &str, locked: bool) -> Result<WeatherState> {
        let world = canonical_world_key(world)?;
        let requested = if !locked && weather.eq_ignore_ascii_case("clear") { "natural" } else { weather };
        let state = self.actor_for(&world)?.set_weather_override(requested, None)?;
        Ok(WeatherState {
            world,
            weather: state.current.unwrap_or_else(|| "clear".to_owned()),
            locked: state.override_weather.is_some(),
            generation: state.network_revision,
        })
    }

    pub fn advance_rust_world(&self, world: &str, steps: u64) -> Result<Vec<WorldEvent>> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.advance(steps)
    }

    pub fn sector(&self, world: &str, position: SectorPos) -> Result<CompactSector> {
        self.actor_for(&canonical_world_key(world)?)?.sector(position)
    }

    pub fn set_tile(
        &self,
        world: &str,
        sector_position: SectorPos,
        tile_index: u16,
        tile: DenseTile,
    ) -> Result<()> {
        self.actor_for(&canonical_world_key(world)?)?
            .set_tile(sector_position, tile_index, tile)
    }

    pub fn sector_snapshot(&self, world: &str, positions: &[SectorPos]) -> Result<Vec<CompactSector>> {
        let actor = self.actor_for(&canonical_world_key(world)?)?;
        positions.iter().copied().map(|position| actor.sector(position)).collect()
    }

    pub fn sector_tile_updates(&self, world: &str, positions: &[SectorPos]) -> Result<Vec<PacketGroup>> {
        let actor = self.actor_for(&canonical_world_key(world)?)?;
        actor.sector_tile_updates(positions.to_vec())
    }

    pub fn spawn_client_item_drop(&self, world: &str, connection_id: u64, drop: crate::item::drop::ClientItemDrop) -> Result<ItemDropState> {
        self.actor_for(&canonical_world_key(world)?)?.spawn_client_item_drop(connection_id, drop)
    }
    pub fn spawn_item_drop(
        &self,
        world: &str,
        descriptor: crate::root::ItemDescriptor,
        position: Vec2<f32>,
        velocity: Vec2<f32>,
        eternal: bool,
        intangible_time: f32,
    ) -> Result<ItemDropState> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.spawn_item_drop(
            descriptor, position, velocity, eternal, intangible_time,
        )
    }

    pub fn pickup_item_drop(
        &self,
        world: &str,
        connection_id: u64,
        entity_id: i32,
        player_uuid: &str,
        player_entity_id: i32,
    ) -> Result<Option<crate::root::ItemDescriptor>> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.pickup_item_drop(
            connection_id,
            entity_id,
            player_uuid,
            player_entity_id,
        )
    }

    pub fn pickup_item_drop_by_id(
        &self,
        world: &str,
        connection_id: u64,
        drop_id: u64,
        player_uuid: &str,
        player_entity_id: i32,
    ) -> Result<crate::root::ItemDescriptor> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.pickup_item_drop_by_id(
            connection_id, drop_id, player_uuid, player_entity_id,
        )
    }

    pub fn remove_item_drop(
        &self,
        world: &str,
        drop_id: u64,
    ) -> Result<Option<crate::root::ItemDescriptor>> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.remove_item_drop(drop_id)
    }

    pub fn modify_tiles(
        &self,
        world: &str,
        request: ModifyTileList,
    ) -> Result<Vec<PositionedTileModification>> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.modify_tiles(request)
    }

    pub fn collect_liquid(
        &self,
        world: &str,
        request: CollectLiquid,
    ) -> Result<crate::root::ItemDescriptor> {
        let world = canonical_world_key(world)?;
        self.actor_for(&world)?.collect_liquid(request)
    }

    pub fn damage_tiles(&self, world: &str, request: DamageTileGroup) -> Result<WorldPacketBroadcast> {
        let world = canonical_world_key(world)?;
        let actor = self.actor_for(&world)?;
        let outcomes = actor.damage_tiles(request)?;
        let mut packets = Vec::with_capacity(outcomes.len().saturating_mul(2));
        let mut broken = false;
        for outcome in outcomes {
            broken |= outcome.broken;
            packets.extend(outcome.packets()?);
        }
        if broken {
            actor.flush()?;
        }
        Ok(WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets,
        })
    }
    pub async fn damage_tiles_async(&self, world: &str, request: DamageTileGroup) -> Result<WorldPacketBroadcast> {
        let world = canonical_world_key(world)?;
        let actor = self.actor_for(&world)?;
        let outcomes = actor.damage_tiles_async(request).await?;
        let mut packets = Vec::with_capacity(outcomes.len().saturating_mul(2));
        let mut broken = false;
        for outcome in outcomes {
            broken |= outcome.broken;
            packets.extend(outcome.packets()?);
        }
        if broken {
            actor.flush_async().await?;
        }
        Ok(WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets,
        })
    }

    pub fn set_dungeon_gravity(
        &self,
        world: &str,
        dungeon_id: u16,
        gravity: Option<f32>,
    ) -> Result<(bool, WorldPacketBroadcast)> {
        let world = canonical_world_key(world)?;
        let changed = self.actor_for(&world)?.set_dungeon_gravity(dungeon_id, gravity)?;
        let packets = if changed { vec![rust_world::set_dungeon_gravity(dungeon_id, gravity)?] } else { Vec::new() };
        Ok((changed, WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets,
        }))
    }

    pub fn set_dungeon_breathable(
        &self,
        world: &str,
        dungeon_id: u16,
        breathable: Option<bool>,
    ) -> Result<(bool, WorldPacketBroadcast)> {
        let world = canonical_world_key(world)?;
        let changed = self.actor_for(&world)?.set_dungeon_breathable(dungeon_id, breathable)?;
        let packets = if changed { vec![rust_world::set_dungeon_breathable(dungeon_id, breathable)] } else { Vec::new() };
        Ok((changed, WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets,
        }))
    }

    pub fn set_dungeon_protected(
        &self,
        world: &str,
        dungeon_id: u16,
        protected: bool,
    ) -> Result<(ProtectionMutationResult, WorldPacketBroadcast)> {
        let world = canonical_world_key(world)?;
        let result = self.actor_for(&world)?.set_dungeon_protected(dungeon_id, protected)?;
        let packet = tile_protocol::update_tile_protection(dungeon_id, protected);
        Ok((result, WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets: vec![packet],
        }))
    }

    pub fn protect_region(
        &self,
        world: &str,
        first: TilePos,
        second: TilePos,
        dungeon_id: u16,
    ) -> Result<(ProtectionMutationResult, WorldPacketBroadcast)> {
        let world = canonical_world_key(world)?;
        let actor = self.actor_for(&world)?;
        let info = actor.world_info()?;
        let geometry = WorldGeometry::new(info.width, info.height);
        let (result, sectors) = actor.protect_region(first, second, dungeon_id)?;
        let mut packets = Vec::with_capacity(sectors.len().saturating_add(1));
        packets.push(tile_protocol::update_tile_protection(dungeon_id, true));
        packets.extend(
            sectors
                .iter()
                .map(|sector| rust_world::tile_array_update(sector, geometry))
                .collect::<Result<Vec<_>>>()?,
        );
        actor.flush()?;
        Ok((result, WorldPacketBroadcast {
            recipients: self.world_clients(&world)?,
            world,
            packets,
        }))
    }

    pub fn protection_at(&self, world: &str, position: TilePos) -> Result<TileProtectionInfo> {
        self.actor_for(&canonical_world_key(world)?)?.protection_at(position)
    }

    pub fn world_clients(&self, world: &str) -> Result<Vec<u64>> {
        let world = canonical_world_key(world)?;
        Ok(self.connection_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("connection World registry poisoned"))?
            .iter()
            .filter_map(|(connection, value)| (value == &world).then_some(*connection))
            .collect())
    }

    pub fn flush_world(&self, world: &str) -> Result<usize> {
        let world = canonical_world_key(world)?;
        match self.loaded_actor(&world)? {
            Some(actor) => actor.flush(),
            None if self.repository.exists(&world) => Ok(0),
            None => bail!("World '{world}' is not Rust-owned"),
        }
    }

    pub fn flush_all(&self) -> Result<usize> {
        let mut flushed = 0usize;
        for actor in self.loaded_actors()? {
            flushed = flushed.saturating_add(actor.flush()?);
        }
        for service in self.item_drops.read()
            .map_err(|_| anyhow::anyhow!("ItemDrop service registry poisoned"))?.values()
        {
            service.flush()?;
            flushed = flushed.saturating_add(1);
        }
        for service in self.containers.read()
            .map_err(|_| anyhow::anyhow!("Container service registry poisoned"))?.values()
        {
            service.flush()?;
            flushed = flushed.saturating_add(1);
        }
        flushed = flushed.saturating_add(self.inventories.flush_all()?);
        self.writeback.flush()?;
        Ok(flushed)
    }

    pub fn writeback(&self) -> &Arc<crate::world::writeback::WriteBackStore> { &self.writeback }

    /// Compress the stored files of older versions (`storage compact`).
    pub fn compact_storage(&self) -> Result<crate::world::packed::CompactReport> {
        self.flush_all()?;
        let mut roots = vec![self.repository.root().to_path_buf()];
        roots.extend(crate::worldgen::celestial_master::stored_chunks().map(Into::into));
        self.writeback.compact(&roots)
    }

    /// Store and unload every World; they load again when next needed.
    /// (`UniverseServer` stopping when the player returns to the title.)
    pub fn unload_all(&self) -> Result<usize> {
        let mut unloaded = 0usize;
        // A World still being made while its player left appears late.
        for _ in 0..8 {
            let worlds = self.loaded_world_keys()?;
            if worlds.is_empty() { break; }
            for world in worlds {
                self.unload_world(&world)?;
                unloaded += 1;
            }
        }
        self.inventories.flush_all()?;
        self.writeback.flush().context("store the unloaded Worlds")?;
        Ok(unloaded)
    }

    pub fn shutdown_all(&self) -> Result<usize> {
        self.flush_all().context("flush gameplay item services before World shutdown")?;
        let actors = self.rust_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
            .iter()
            .map(|(world, actor)| (world.clone(), actor.clone()))
            .collect::<Vec<_>>();
        let mut stopped = 0usize;
        let mut first_error = None;
        for (world, actor) in actors {
            match actor.shutdown() {
                Ok(_) => {
                    self.rust_worlds
                        .write()
                        .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
                        .remove(&world);
                    stopped = stopped.saturating_add(1);
                }
                Err(error) => {
                    tracing::error!(%world, %error, "failed to flush and stop Rust World actor");
                    if first_error.is_none() {
                        first_error = Some(error.context(format!("flush and stop Rust World '{world}'")));
                    }
                }
            }
        }
        if let Some(error) = first_error { return Err(error); }
        self.writeback.flush().context("final durable storage checkpoint")?;
        Ok(stopped)
    }

    pub fn loaded_rust_world_count(&self) -> Result<usize> {
        Ok(self.rust_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
            .len())
    }

    pub fn storage_stats(&self, world: &str) -> Result<WorldStorageStats> {
        let world = canonical_world_key(world)?;
        if let Some(actor) = self.loaded_actor(&world)? {
            return actor.storage_stats();
        }
        if !self.repository.exists(&world) {
            bail!("World '{world}' is not Rust-owned");
        }
        Ok(unloaded_rust_storage_stats(
            &world,
            self.repository.sector_count(&world)?,
        ))
    }

    fn loaded_actor(&self, world: &str) -> Result<Option<Arc<WorldActor>>> {
        Ok(self.rust_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
            .get(world)
            .cloned())
    }

    fn loaded_actors(&self) -> Result<Vec<Arc<WorldActor>>> {
        Ok(self.rust_worlds
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?
            .values()
            .cloned()
            .collect())
    }

    fn actor_for(&self, world: &str) -> Result<Arc<WorldActor>> {
        if let Some(actor) = self.loaded_actor(world)? {
            return Ok(actor);
        }
        let metadata = self.repository.load_metadata(world)?;
        let item_drops = self.item_drops(world)?;
        let containers = self.containers(world)?;
        let objects = self.objects(world)?;
        let actor = Arc::new(WorldActor::spawn_persistent_with_services(
            metadata,
            self.repository.clone(),
            self.root.clone(),
            Some(item_drops),
            Some(containers),
            Some(objects),
            self.provider.clone(),
            self.gameplay_lua.clone(),
            self.engine_config.clone(),
            self.sector_cache_limit,
            self.command_queue_capacity,
            Some(self.metrics_api.clone()),
        )?);
        let mut registry = self.rust_worlds
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World registry poisoned"))?;
        Ok(registry.entry(world.to_owned()).or_insert_with(|| actor.clone()).clone())
    }
}

pub(crate) fn initial_client_sector_positions(info: &WorldInfo) -> Result<BTreeSet<SectorPos>> {
    let sectors_x = i32::try_from(info.width.div_ceil(WORLD_SECTOR_SIZE as u32))?;
    let sectors_y = i32::try_from(info.height.div_ceil(WORLD_SECTOR_SIZE as u32))?;
    if sectors_x <= 0 || sectors_y <= 0 {
        bail!("World '{}' has invalid sector geometry", info.world);
    }
    let center_x = (info.spawn[0].floor() as i32).div_euclid(WORLD_SECTOR_SIZE);
    let center_y = (info.spawn[1].floor() as i32).div_euclid(WORLD_SECTOR_SIZE);
    let mut positions = BTreeSet::new();
    for sy in center_y - INITIAL_TERRAIN_RADIUS_Y..=center_y + INITIAL_TERRAIN_RADIUS_Y {
        if !(0..sectors_y).contains(&sy) {
            continue;
        }
        for sx in center_x - INITIAL_TERRAIN_RADIUS_X..=center_x + INITIAL_TERRAIN_RADIUS_X {
            let sx = match info.topology {
                WorldTopology::Cyclic => sx.rem_euclid(sectors_x),
                WorldTopology::Barriered if (0..sectors_x).contains(&sx) => sx,
                WorldTopology::Barriered => continue,
            };
            positions.insert(SectorPos::new(sx, sy));
        }
    }
    Ok(positions)
}

/// World ids are parsed literally, as Vanilla `parseWorldId` does; there are no
/// aliases (`spawn`/`testworld` were Flux development shortcuts).
pub fn canonical_world_key(world: &str) -> Result<String> {
    let world_id = WorldId::parse(world).context("parse World id")?;
    if matches!(&world_id, WorldId::Nowhere) {
        bail!("Nowhere does not identify a loadable World");
    }
    Ok(world_id.to_string())
}

fn repository_world_info(metadata: &RustWorldMetadata, persisted_sectors: usize) -> WorldInfo {
    WorldInfo {
        world: metadata.world_key.clone(),
        backend: WorldBackend::Rust,
        actor_loaded: false,
        generation: metadata.generation,
        width: metadata.geometry.width(),
        height: metadata.geometry.height(),
        topology: metadata.topology,
        protected_dungeon_ids: metadata.protected_dungeon_ids.iter().copied().collect(),
        spawn: [metadata.spawn.x, metadata.spawn.y],
        respawn_in_world: metadata.respawn_in_world,
        clock_scale: metadata.clock_scale,
        epoch_time: metadata.epoch_time,
        loaded_sectors: Vec::new(),
        persisted_sectors,
    }
}

fn unloaded_rust_storage_stats(world: &str, persisted_sectors: usize) -> WorldStorageStats {
    WorldStorageStats {
        world: world.to_owned(),
        backend: WorldBackend::Rust,
        persisted_sectors,
        cached_sectors: 0,
        pinned_sectors: 0,
        dirty_sectors: 0,
        metadata_dirty: false,
        estimated_cached_bytes: 0,
        evictions: 0,
        global_writeback: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_keys_have_no_development_aliases() {
        assert!(canonical_world_key("spawn").is_err());
        assert!(canonical_world_key("testworld").is_err());
        assert_eq!(canonical_world_key("InstanceWorld:AniDevWorld").unwrap(), "InstanceWorld:AniDevWorld:-:-");
    }

    #[test]
    fn initial_cyclic_window_wraps_and_deduplicates() {
        let info = WorldInfo {
            world: "CelestialWorld:1:2:3:1".to_owned(),
            backend: WorldBackend::Rust,
            actor_loaded: false,
            generation: 1,
            width: 128,
            height: 128,
            topology: WorldTopology::Cyclic,
            protected_dungeon_ids: Vec::new(),
            spawn: [1.0, 64.0],
            respawn_in_world: true,
            clock_scale: 1.0,
            epoch_time: 0.0,
            loaded_sectors: Vec::new(),
            persisted_sectors: 16,
        };
        let positions = initial_client_sector_positions(&info).unwrap();
        assert!(positions.contains(&SectorPos::new(3, 2)));
        assert!(positions.contains(&SectorPos::new(0, 2)));
        assert_eq!(positions.len(), 16);
    }
}
