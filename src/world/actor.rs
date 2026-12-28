use crate::{
    config::EngineConfig,
    entity::{
        EntityArenaStats, EntityBroadcast, EntityCreate, EntityDamageResult, EntityDestroy, EntityHandle,
        EntityInteractionAction, EntityRuntimeStats, EntityType, EntityUpdateSet,
    },
    game::{SectorPos, TilePos, Vec2, WorldId},
    gameplay_lua::{WorldGameplayLuaFactory, WorldGameplayLuaRuntime},
    item::{ContainerService, ItemDropService, ItemDropState, ObjectPlacementOrientation, ObjectService},
    root::{ItemDescriptor, RustRoot},
    network::protocol::PacketGroup,
    world::{
        provider::{ProviderRuntimeHandle, ProviderWorldHandle},
        kernel::{TimerId, WorldEvent, WorldSnapshot},
        runtime::RustWorldRuntime,
        tick_scheduler::WorldTickScheduler,
        w2::{
            repository::{RustWorldMetadata, RustWorldRepository},
            sector::{CompactSector, DenseTile},
            types::{
                ProtectionMutationResult, TileProtectionInfo, WorldInfo, WorldMutationResult,
                WorldPerformanceStats, WorldStorageStats,
            },
        },
        tile_modification::{CollectLiquid, ModifyTileList, PositionedTileModification},
        tile_protocol::{DamageTileGroup, TileDamageResult},
    },
};
use anyhow::{anyhow, bail, Context, Result};
use async_channel::{Receiver, Sender, TryRecvError, TrySendError};
use serde_json::Value;
use std::{
    panic::{self, AssertUnwindSafe},
    sync::{atomic::{AtomicU64, Ordering}, mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const DROP_TIMEOUT: Duration = Duration::from_secs(2);
const QUEUE_RETRY_DELAY: Duration = Duration::from_millis(1);
const LIVE_TICK_POLL: Duration = Duration::from_millis(1);
const MAX_LIVE_TICK_CATCHUP: usize = 4;
const COMMAND_LINGER: Duration = Duration::from_millis(1);

// Count a continuous run of overdue ticks across command batches. Busy
// worlds often yield after every tick, so a loop-local limit never fires.
#[derive(Default)]
struct CatchupBudget(usize);

impl CatchupBudget {
    fn finish(&mut self, ticks: usize, overdue: bool) -> bool {
        self.0 += ticks;
        let exhausted = overdue && self.0 >= MAX_LIVE_TICK_CATCHUP;
        if !overdue || exhausted {
            self.0 = 0;
        }
        exhausted
    }
}

/// The clients' turn between two overdue ticks. A client's next packet is only
/// sent to the World once the previous one is answered, so counting the queue
/// after a tick would let through one packet per tick. WorldServerThread
/// handles everything that has arrived between two updates: after a tick that
/// took longer than its interval, commands are taken until none follows
/// within `COMMAND_LINGER`, for at most the time that tick took.
#[derive(Default)]
struct CommandTurn {
    /// Commands that were waiting when the last ticks ended.
    waiting: usize,
    /// End of the turn; None when the World keeps its pace.
    until: Option<Instant>,
    /// Since when the queue is empty; None while commands are handled.
    empty_since: Option<Instant>,
}

impl CommandTurn {
    fn begin(&mut self, waiting: usize, now: Instant, tick: Duration, interval: Duration) {
        self.waiting = waiting;
        self.until = (tick > interval).then(|| now + tick);
        self.empty_since = None;
    }

    fn command(&mut self) {
        self.waiting = self.waiting.saturating_sub(1);
        self.empty_since = None;
    }

    fn empty(&mut self, now: Instant) {
        self.waiting = 0;
        self.empty_since.get_or_insert(now);
    }

    fn over(&self, now: Instant) -> bool {
        self.waiting == 0
            && (self.until.is_none_or(|until| now >= until) || self.empty_since.is_some_and(|since| now >= since + COMMAND_LINGER))
    }
}

#[test]
fn a_slow_tick_leaves_clients_a_bounded_turn() {
    let (start, ms) = (Instant::now(), Duration::from_millis);
    let mut turn = CommandTurn::default();
    // On pace: only what was waiting.
    turn.begin(1, start, ms(5), ms(16));
    assert!(!turn.over(start));
    turn.command();
    assert!(turn.over(start));
    // Behind: every follow-up packet, until none comes or the turn ends.
    turn.begin(0, start, ms(100), ms(16));
    for step in 0..100 {
        assert!(!turn.over(start + ms(step)));
        turn.command();
    }
    assert!(turn.over(start + ms(100)));
    turn.begin(0, start, ms(100), ms(16));
    turn.empty(start);
    assert!(!turn.over(start));
    assert!(turn.over(start + COMMAND_LINGER));
}

#[test]
fn command_yields_preserve_catchup_limit() {
    let mut budget = CatchupBudget::default();
    for _ in 1..MAX_LIVE_TICK_CATCHUP {
        assert!(!budget.finish(1, true));
    }
    assert!(budget.finish(1, true));
    assert!(!budget.finish(2, true));
    assert!(!budget.finish(1, false));
    assert!(!budget.finish(2, true));
    assert!(budget.finish(2, true));
}
const LIVE_METRICS_INTERVAL: Duration = Duration::from_secs(10);

pub enum WorldCommand {
    /// Cold-path closure run on the World owner (warps, spawn targets,
    /// universe actions). The closure answers through its own responder.
    Execute {
        action: Box<dyn FnOnce(&mut RustWorldRuntime) + Send>,
    },
    SetProperty {
        key: String,
        value: Value,
        response: Responder<WorldEvent>,
    },
    GetProperty {
        key: String,
        response: Responder<Option<Value>>,
    },
    RemoveProperty {
        key: String,
        response: Responder<Option<WorldEvent>>,
    },
    ScheduleTimer {
        label: String,
        after_steps: u64,
        repeat_every_steps: Option<u64>,
        response: Responder<(TimerId, WorldEvent)>,
    },
    CancelTimer {
        timer_id: TimerId,
        response: Responder<Option<WorldEvent>>,
    },
    Advance {
        steps: u64,
        response: Responder<Vec<WorldEvent>>,
    },
    Snapshot {
        response: Responder<WorldSnapshot>,
    },
    SetClockScale {
        scale: f32,
        response: Responder<WorldMutationResult>,
    },
    SetSpawn {
        position: Vec2<f32>,
        respawn_in_world: bool,
        response: Responder<WorldMutationResult>,
    },
    WeatherSnapshot {
        response: Responder<crate::world::weather::WeatherSnapshot>,
    },
    SetWeatherOverride {
        weather: String,
        duration_ticks: Option<u64>,
        response: Responder<crate::world::weather::WeatherSnapshot>,
    },
    WeatherNetState {
        response: Responder<(u64, Vec<u8>)>,
    },
    Sector {
        position: SectorPos,
        response: Responder<CompactSector>,
    },
    SectorTileUpdates {
        positions: Vec<SectorPos>,
        /// The client asking, and all sectors it has with these.
        viewer: Option<(u64, std::collections::BTreeSet<SectorPos>)>,
        response: Responder<Vec<PacketGroup>>,
    },
    SetTile {
        sector_position: SectorPos,
        tile_index: u16,
        tile: DenseTile,
        response: Responder<()>,
    },
    SetDungeonGravity {
        dungeon_id: u16,
        gravity: Option<f32>,
        response: Responder<bool>,
    },
    SetDungeonBreathable {
        dungeon_id: u16,
        breathable: Option<bool>,
        response: Responder<bool>,
    },
    SetDungeonProtected {
        dungeon_id: u16,
        protected: bool,
        response: Responder<ProtectionMutationResult>,
    },
    ProtectRegion {
        first: TilePos,
        second: TilePos,
        dungeon_id: u16,
        response: Responder<(ProtectionMutationResult, Vec<CompactSector>)>,
    },
    ProtectionAt {
        position: TilePos,
        response: Responder<TileProtectionInfo>,
    },
    DamageTiles {
        request: DamageTileGroup,
        response: Responder<Vec<TileDamageResult>>,
    },
    ModifyTiles {
        request: ModifyTileList,
        response: Responder<Vec<PositionedTileModification>>,
    },
    CollectLiquid {
        request: CollectLiquid,
        response: Responder<ItemDescriptor>,
    },
    SpawnClientItemDrop {
        connection_id: u64,
        drop: crate::item::drop::ClientItemDrop,
        response: Responder<ItemDropState>,
    },
    SpawnItemDrop {
        descriptor: ItemDescriptor,
        position: Vec2<f32>,
        velocity: Vec2<f32>,
        eternal: bool,
        intangible_time: f32,
        response: Responder<ItemDropState>,
    },
    PickupItemDrop {
        connection_id: u64,
        entity_id: i32,
        player_uuid: String,
        player_entity_id: i32,
        response: Responder<Option<ItemDescriptor>>,
    },
    PickupItemDropById {
        connection_id: u64,
        drop_id: u64,
        player_uuid: String,
        player_entity_id: i32,
        response: Responder<ItemDescriptor>,
    },
    RemoveItemDrop {
        drop_id: u64,
        response: Responder<Option<ItemDescriptor>>,
    },
    SpawnContainerObject {
        container_id: u64,
        response: Responder<i32>,
    },
    SpawnPlacedContainerObject {
        container_id: u64,
        response: Responder<i32>,
    },
    RefreshContainer {
        container_id: u64,
        response: Responder<()>,
    },
    FindValidObjectOrientation {
        position: [i32; 2],
        direction_affinity: u8,
        orientations: Vec<ObjectPlacementOrientation>,
        response: Responder<Option<usize>>,
    },
    SpawnObject {
        object_id: u64,
        response: Responder<i32>,
    },
    HarvestObject {
        entity_id: i32,
        response: Responder<bool>,
    },
    InteractObject {
        entity_id: i32,
        source_id: i32,
        source_position: [f32; 2],
        interact_position: [f32; 2],
        response: Responder<Option<EntityInteractionAction>>,
    },
    Flush {
        response: Responder<usize>,
    },
    ClientSnapshot { player_start: Option<[f32; 2]>, response: Responder<crate::world::w2::RustWorldClientSnapshot> },
    WorldInfo {
        response: Responder<WorldInfo>,
    },
    StorageStats {
        response: Responder<WorldStorageStats>,
    },
    PerformanceStats {
        response: Responder<WorldPerformanceStats>,
    },
    AttachClient {
        connection_id: u64,
        response: Responder<EntityBroadcast>,
    },
    DetachClient {
        connection_id: u64,
        response: Responder<EntityBroadcast>,
    },
    DrainEntityPackets {
        connection_id: u64,
        maximum_packets: usize,
        response: Responder<Vec<Arc<PacketGroup>>>,
    },
    RegisterClientEntity {
        connection_id: u64,
        create: EntityCreate,
        response: Responder<EntityBroadcast>,
    },
    ApplyClientEntityUpdates {
        connection_id: u64,
        updates: EntityUpdateSet,
        response: Responder<EntityBroadcast>,
    },
    DestroyClientEntity {
        connection_id: u64,
        destroy: EntityDestroy,
        response: Responder<EntityBroadcast>,
    },
    EntityStats {
        response: Responder<EntityArenaStats>,
    },
    EntityType {
        entity_id: i32,
        response: Responder<Option<EntityType>>,
    },
    EntityOwner {
        entity_id: i32,
        response: Responder<Option<u16>>,
    },
    PlayerPosition {
        connection_id: u64,
        response: Responder<Option<[f32; 2]>>,
    },
    NativeCombat {
        operation: u32, request: Value, response: Responder<bool>,
    },
    /// Client `EntityMessage` aimed at a server-master entity. `None` means
    /// the target is not a server entity of this World.
    ServerEntityMessage {
        /// Sending connection (0 = the server itself).
        connection: u64,
        target: crate::world::tile_protocol::EntityMessageTarget,
        message: String,
        arguments: Vec<Value>,
        response: Responder<Option<std::result::Result<Value, String>>>,
    },
    ConnectWire {
        packet: crate::world::wiring::ConnectWire,
        response: Responder<()>,
    },
    DisconnectAllWires {
        packet: crate::world::wiring::DisconnectAllWires,
        response: Responder<()>,
    },
    /// Client `EntityMessageResponse` for a message a server script sent.
    CompleteEntityMessage {
        request_id: [u8; 16],
        responder: u16,
        result: std::result::Result<Value, String>,
        response: Responder<bool>,
    },
    ApplyServerEntityDamage {
        entity_id: i32,
        amount: f32,
        response: Responder<EntityDamageResult>,
    },
    /// Client combat packet for the server DamageManager (Vanilla 1:1).
    ServerCombat {
        input: crate::combat::ServerCombatInput,
        response: Responder<()>,
    },
    IsServerCreature {
        entity_id: i32,
        response: Responder<bool>,
    },
    SetClientEntityInterest {
        connection_id: u64,
        center: Vec2<f32>,
        radius: f32,
        window: Option<[i32; 4]>,
        player_entity_id: Option<i32>,
        combat_protected: bool,
        response: Responder<()>,
    },
    SpawnMonster {
        archetype: String,
        seed: u64,
        position: Vec2<f32>,
        response: Responder<EntityHandle>,
    },
    SpawnNpc {
        archetype: String,
        seed: u64,
        position: Vec2<f32>,
        response: Responder<EntityHandle>,
    },
    SpawnClientEntity {
        spawn: crate::entity::client_spawn::ClientSpawn,
        response: Responder<()>,
    },
    ServerEntityStats {
        response: Responder<EntityRuntimeStats>,
    },
    Shutdown {
        response: Responder<WorldSnapshot>,
    },
}

impl WorldCommand {
    fn callback_name(&self) -> &'static str {
        match self {
            Self::Execute { .. } => "execute",
            Self::SetProperty { .. } => "set_property",
            Self::GetProperty { .. } => "get_property",
            Self::RemoveProperty { .. } => "remove_property",
            Self::ScheduleTimer { .. } => "schedule_timer",
            Self::CancelTimer { .. } => "cancel_timer",
            Self::Advance { .. } => "advance",
            Self::Snapshot { .. } => "snapshot",
            Self::SetClockScale { .. } => "set_clock_scale",
            Self::SetSpawn { .. } => "set_spawn",
            Self::WeatherSnapshot { .. } => "weather_snapshot",
            Self::SetWeatherOverride { .. } => "set_weather_override",
            Self::WeatherNetState { .. } => "weather_net_state",
            Self::Sector { .. } => "sector",
            Self::SectorTileUpdates { .. } => "sector_tile_updates",
            Self::SetTile { .. } => "set_tile",
            Self::SetDungeonGravity { .. } => "set_dungeon_gravity",
            Self::SetDungeonBreathable { .. } => "set_dungeon_breathable",
            Self::SetDungeonProtected { .. } => "set_dungeon_protected",
            Self::ProtectRegion { .. } => "protect_region",
            Self::ProtectionAt { .. } => "protection_at",
            Self::DamageTiles { .. } => "damage_tiles",
            Self::ModifyTiles { .. } => "modify_tiles",
            Self::CollectLiquid { .. } => "collect_liquid",
            Self::SpawnClientItemDrop { .. } => "spawn_client_item_drop",
            Self::SpawnItemDrop { .. } => "spawn_item_drop",
            Self::PickupItemDrop { .. } => "pickup_item_drop",
            Self::PickupItemDropById { .. } => "pickup_item_drop_by_id",
            Self::RemoveItemDrop { .. } => "remove_item_drop",
            Self::SpawnContainerObject { .. } => "spawn_container_object",
            Self::SpawnPlacedContainerObject { .. } => "spawn_placed_container_object",
            Self::RefreshContainer { .. } => "refresh_container",
            Self::FindValidObjectOrientation { .. } => "find_valid_object_orientation",
            Self::SpawnObject { .. } => "spawn_object",
            Self::HarvestObject { .. } => "harvest_object",
            Self::InteractObject { .. } => "interact_object",
            Self::Flush { .. } => "flush",
            Self::ClientSnapshot { .. } => "client_snapshot",
            Self::WorldInfo { .. } => "world_info",
            Self::StorageStats { .. } => "storage_stats",
            Self::PerformanceStats { .. } => "performance_stats",
            Self::AttachClient { .. } => "attach_client",
            Self::DetachClient { .. } => "detach_client",
            Self::DrainEntityPackets { .. } => "drain_entity_packets",
            Self::RegisterClientEntity { .. } => "register_client_entity",
            Self::ApplyClientEntityUpdates { .. } => "apply_client_entity_updates",
            Self::DestroyClientEntity { .. } => "destroy_client_entity",
            Self::EntityStats { .. } => "entity_stats",
            Self::EntityType { .. } => "entity_type",
            Self::EntityOwner { .. } => "entity_owner",
            Self::PlayerPosition { .. } => "player_position",
            Self::NativeCombat { .. } => "native_combat",
            Self::ServerEntityMessage { .. } => "server_entity_message",
            Self::ConnectWire { .. } => "connect_wire",
            Self::DisconnectAllWires { .. } => "disconnect_all_wires",
            Self::CompleteEntityMessage { .. } => "complete_entity_message",
            Self::ApplyServerEntityDamage { .. } => "apply_server_entity_damage",
            Self::ServerCombat { .. } => "server_combat",
            Self::IsServerCreature { .. } => "is_server_creature",
            Self::SetClientEntityInterest { .. } => "set_client_entity_interest",
            Self::SpawnMonster { .. } => "spawn_monster",
            Self::SpawnNpc { .. } => "spawn_npc",
            Self::SpawnClientEntity { .. } => "spawn_client_entity",
            Self::ServerEntityStats { .. } => "server_entity_stats",
            Self::Shutdown { .. } => "shutdown",
        }
    }
}

/// Thread-safe command handle for one single-owner Rust World.
///
/// The actor itself can be shared through `Arc`; mutable World state never can.
pub struct WorldActor {
    sender: Sender<WorldCommand>,
    stopped: Mutex<mpsc::Receiver<()>>,
    join: Mutex<Option<JoinHandle<()>>>,
    queue_capacity: usize,
    world_step: Arc<AtomicU64>,
}

impl WorldActor {
    pub fn spawn(world_id: WorldId, queue_capacity: usize) -> Result<Self> {
        Self::spawn_runtime(
            RustWorldRuntime::ephemeral(world_id),
            queue_capacity,
            EngineConfig::default(),
            None,
            None,
            None,
        )
    }

    pub fn spawn_persistent(
        metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        maximum_cached_sectors: usize,
        queue_capacity: usize,
    ) -> Result<Self> {
        let runtime = RustWorldRuntime::persistent(
            metadata,
            repository,
            None,
            maximum_cached_sectors,
        )?;
        Self::spawn_runtime(runtime, queue_capacity, EngineConfig::default(), None, None, None)
    }

    pub fn spawn_persistent_with_root(
        metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        root: Arc<RustRoot>,
        maximum_cached_sectors: usize,
        queue_capacity: usize,
    ) -> Result<Self> {
        Self::spawn_persistent_with_root_and_engine(
            metadata,
            repository,
            root,
            EngineConfig::default(),
            maximum_cached_sectors,
            queue_capacity,
        )
    }

    pub fn spawn_persistent_with_root_and_engine(
        metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        root: Arc<RustRoot>,
        engine: EngineConfig,
        maximum_cached_sectors: usize,
        queue_capacity: usize,
    ) -> Result<Self> {
        Self::spawn_persistent_with_services(
            metadata,
            repository,
            root,
            None,
            None,
            None,
            None,
            None,
            engine,
            maximum_cached_sectors,
            queue_capacity,
            None,
        )
    }

    pub fn spawn_persistent_with_services(
        metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        root: Arc<RustRoot>,
        item_drops: Option<Arc<ItemDropService>>,
        containers: Option<Arc<ContainerService>>,
        objects: Option<Arc<ObjectService>>,
        provider: Option<Arc<ProviderRuntimeHandle>>,
        gameplay_lua: Option<Arc<WorldGameplayLuaFactory>>,
        engine: EngineConfig,
        maximum_cached_sectors: usize,
        queue_capacity: usize,
        metrics_api: Option<crate::api::metrics::MetricsApi>,
    ) -> Result<Self> {
        let scheduler_engine = engine.clone();
        let runtime = RustWorldRuntime::persistent_with_engine(
            metadata,
            repository,
            Some(root),
            item_drops,
            containers,
            objects,
            engine,
            maximum_cached_sectors,
        )?;
        Self::spawn_runtime(runtime, queue_capacity, scheduler_engine, metrics_api, provider, gameplay_lua)
    }

    fn spawn_runtime(
        world: RustWorldRuntime,
        queue_capacity: usize,
        engine: EngineConfig,
        metrics_api: Option<crate::api::metrics::MetricsApi>,
        host_runtime: Option<Arc<ProviderRuntimeHandle>>,
        gameplay_lua_factory: Option<Arc<WorldGameplayLuaFactory>>,
    ) -> Result<Self> {
        if queue_capacity == 0 {
            return Err(anyhow!("World command queue capacity must be greater than zero"));
        }
        let world_id = world.world_id().to_string();
        let world_step = Arc::new(AtomicU64::new(world.world_step()));
        let actor_world_step = world_step.clone();
        let (sender, receiver) = async_channel::bounded(queue_capacity);
        let (stopped_sender, stopped) = mpsc::sync_channel(1);
        let (startup_sender, startup_receiver) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
        let name = format!("flux-world-{}", compact_thread_name(&world_id));
        let join = thread::Builder::new()
            .name(name)
            .spawn(move || {
                let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                    let mut world = world;
                    let mut gameplay_lua = match gameplay_lua_factory {
                        Some(factory) => match factory.create_for_world(&world_id) {
                            Ok(runtime) => Some(runtime),
                            Err(error) => {
                                let _ = startup_sender.send(Err(format!("attach WorldGameplayLuaRuntime: {error:#}")));
                                return;
                            }
                        },
                        None => None,
                    };
                    let mut host_world = match host_runtime {
                        Some(runtime) => match runtime.create_world(&mut world) {
                            Ok(world) => Some(world),
                            Err(error) => {
                                let _ = startup_sender.send(Err(format!("{error:#}")));
                                return;
                            }
                        },
                        None => None,
                    };
                    let _ = startup_sender.send(Ok(()));
                    actor_loop(
                        world,
                        receiver,
                        queue_capacity,
                        actor_world_step,
                        engine,
                        metrics_api,
                        host_world.take(),
                        gameplay_lua.take(),
                    )
                }));
                let _ = stopped_sender.send(());
                if let Err(payload) = outcome {
                    panic::resume_unwind(payload);
                }
            })
            .context("spawn Rust World owner thread")?;
        match startup_receiver.recv_timeout(COMMAND_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                let _ = join.join();
                return Err(anyhow!("attach World owner-thread runtimes: {error}"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(anyhow!("Rust World owner startup exceeded {} ms", COMMAND_TIMEOUT.as_millis()));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = join.join();
                return Err(anyhow!("Rust World owner stopped during startup"));
            }
        }
        Ok(Self {
            sender,
            stopped: Mutex::new(stopped),
            join: Mutex::new(Some(join)),
            queue_capacity,
            world_step,
        })
    }

    pub fn set_property(&self, key: impl Into<String>, value: Value) -> Result<WorldEvent> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetProperty {
            key: key.into(),
            value,
            response,
        })
    }

    /// Run `action` on the World owner and return its result.
    pub fn execute<T: Send + 'static>(&self, action: impl FnOnce(&mut RustWorldRuntime) -> Result<T> + Send + 'static) -> Result<T> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Execute {
            action: Box::new(move |world| { let _ = response.send(action(world)); }),
        })
    }

    pub async fn execute_async<T: Send + 'static>(&self, action: impl FnOnce(&mut RustWorldRuntime) -> Result<T> + Send + 'static) -> Result<T> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Execute {
            action: Box::new(move |world| { let _ = response.send(action(world)); }),
        }).await
    }

    pub fn property(&self, key: impl Into<String>) -> Result<Option<Value>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::GetProperty { key: key.into(), response })
    }

    pub fn remove_property(&self, key: impl Into<String>) -> Result<Option<WorldEvent>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::RemoveProperty {
            key: key.into(),
            response,
        })
    }

    pub fn schedule_timer(
        &self,
        label: impl Into<String>,
        after_steps: u64,
        repeat_every_steps: Option<u64>,
    ) -> Result<(TimerId, WorldEvent)> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ScheduleTimer {
            label: label.into(),
            after_steps,
            repeat_every_steps,
            response,
        })
    }

    pub fn cancel_timer(&self, timer_id: TimerId) -> Result<Option<WorldEvent>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::CancelTimer {
            timer_id,
            response,
        })
    }

    pub fn advance(&self, steps: u64) -> Result<Vec<WorldEvent>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Advance {
            steps,
            response,
        })
    }

    pub fn snapshot(&self) -> Result<WorldSnapshot> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Snapshot { response })
    }

    pub fn set_clock_scale(&self, scale: f32) -> Result<WorldMutationResult> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetClockScale {
            scale,
            response,
        })
    }

    pub fn set_spawn(
        &self,
        position: Vec2<f32>,
        respawn_in_world: bool,
    ) -> Result<WorldMutationResult> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetSpawn {
            position,
            respawn_in_world,
            response,
        })
    }

    pub fn weather_snapshot(&self) -> Result<crate::world::weather::WeatherSnapshot> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::WeatherSnapshot { response })
    }

    pub fn set_weather_override(&self, weather: impl Into<String>, duration_ticks: Option<u64>) -> Result<crate::world::weather::WeatherSnapshot> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetWeatherOverride {
            weather: weather.into(), duration_ticks, response,
        })
    }

    pub fn weather_net_state(&self) -> Result<(u64, Vec<u8>)> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::WeatherNetState { response })
    }

    pub fn sector(&self, position: SectorPos) -> Result<CompactSector> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Sector {
            position,
            response,
        })
    }

    pub fn sector_tile_updates(&self, positions: Vec<SectorPos>) -> Result<Vec<PacketGroup>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SectorTileUpdates {
            positions,
            viewer: None,
            response,
        })
    }

    pub fn set_tile(
        &self,
        sector_position: SectorPos,
        tile_index: u16,
        tile: DenseTile,
    ) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetTile {
            sector_position,
            tile_index,
            tile,
            response,
        })
    }

    pub fn set_dungeon_gravity(&self, dungeon_id: u16, gravity: Option<f32>) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetDungeonGravity {
            dungeon_id, gravity, response,
        })
    }

    pub fn set_dungeon_breathable(&self, dungeon_id: u16, breathable: Option<bool>) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetDungeonBreathable {
            dungeon_id, breathable, response,
        })
    }

    pub fn set_dungeon_protected(&self, dungeon_id: u16, protected: bool) -> Result<ProtectionMutationResult> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetDungeonProtected {
            dungeon_id, protected, response,
        })
    }

    pub fn protect_region(
        &self,
        first: TilePos,
        second: TilePos,
        dungeon_id: u16,
    ) -> Result<(ProtectionMutationResult, Vec<CompactSector>)> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ProtectRegion {
            first, second, dungeon_id, response,
        })
    }

    pub fn protection_at(&self, position: TilePos) -> Result<TileProtectionInfo> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ProtectionAt { position, response })
    }

    pub fn damage_tiles(&self, damage: DamageTileGroup) -> Result<Vec<TileDamageResult>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DamageTiles { request: damage, response })
    }

    pub fn modify_tiles(&self, request_value: ModifyTileList) -> Result<Vec<PositionedTileModification>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ModifyTiles {
            request: request_value,
            response,
        })
    }

    pub fn collect_liquid(&self, request_value: CollectLiquid) -> Result<ItemDescriptor> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::CollectLiquid {
            request: request_value,
            response,
        })
    }

    pub fn spawn_client_item_drop(&self, connection_id: u64, drop: crate::item::drop::ClientItemDrop) -> Result<ItemDropState> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnClientItemDrop { connection_id, drop, response })
    }
    pub fn spawn_item_drop(
        &self,
        descriptor: ItemDescriptor,
        position: Vec2<f32>,
        velocity: Vec2<f32>,
        eternal: bool,
        intangible_time: f32,
    ) -> Result<ItemDropState> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnItemDrop {
            descriptor, position, velocity, eternal, intangible_time, response,
        })
    }

    pub fn pickup_item_drop(
        &self,
        connection_id: u64,
        entity_id: i32,
        player_uuid: impl Into<String>,
        player_entity_id: i32,
    ) -> Result<Option<ItemDescriptor>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::PickupItemDrop {
            connection_id,
            entity_id,
            player_uuid: player_uuid.into(),
            player_entity_id,
            response,
        })
    }

    pub fn pickup_item_drop_by_id(
        &self,
        connection_id: u64,
        drop_id: u64,
        player_uuid: impl Into<String>,
        player_entity_id: i32,
    ) -> Result<ItemDescriptor> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::PickupItemDropById {
            connection_id,
            drop_id,
            player_uuid: player_uuid.into(),
            player_entity_id,
            response,
        })
    }

    pub fn remove_item_drop(&self, drop_id: u64) -> Result<Option<ItemDescriptor>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::RemoveItemDrop {
            drop_id, response,
        })
    }

    pub fn spawn_container_object(&self, container_id: u64) -> Result<i32> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnContainerObject {
            container_id,
            response,
        })
    }

    pub fn spawn_placed_container_object(&self, container_id: u64) -> Result<i32> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnPlacedContainerObject {
            container_id,
            response,
        })
    }

    pub fn refresh_container(&self, container_id: u64) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::RefreshContainer {
            container_id,
            response,
        })
    }

    pub fn find_valid_object_orientation(
        &self,
        position: [i32; 2],
        direction_affinity: u8,
        orientations: Vec<ObjectPlacementOrientation>,
    ) -> Result<Option<usize>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::FindValidObjectOrientation {
            position, direction_affinity, orientations, response,
        })
    }

    pub fn spawn_object(&self, object_id: u64) -> Result<i32> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnObject {
            object_id,
            response,
        })
    }

    pub fn harvest_object(&self, entity_id: i32) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::HarvestObject {
            entity_id,
            response,
        })
    }

    pub fn interact_object(&self, entity_id: i32, source_id: i32, source_position: [f32; 2], interact_position: [f32; 2]) -> Result<Option<EntityInteractionAction>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::InteractObject {
            entity_id,
            source_id,
            source_position,
            interact_position,
            response,
        })
    }

    pub fn flush(&self) -> Result<usize> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Flush { response })
    }

    pub fn client_snapshot(&self, player_start: Option<[f32; 2]>) -> Result<crate::world::w2::RustWorldClientSnapshot> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ClientSnapshot { player_start, response })
    }

    pub fn world_info(&self) -> Result<WorldInfo> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::WorldInfo { response })
    }

    pub fn storage_stats(&self) -> Result<WorldStorageStats> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::StorageStats { response })
    }

    pub fn performance_stats(&self) -> Result<WorldPerformanceStats> {
        request(&self.sender, COMMAND_TIMEOUT, |response| {
            WorldCommand::PerformanceStats { response }
        })
    }

    pub fn attach_client(&self, connection_id: u64) -> Result<EntityBroadcast> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::AttachClient {
            connection_id,
            response,
        })
    }

    pub fn detach_client(&self, connection_id: u64) -> Result<EntityBroadcast> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DetachClient {
            connection_id,
            response,
        })
    }

    pub fn drain_entity_packets(
        &self,
        connection_id: u64,
        maximum_packets: usize,
    ) -> Result<Vec<Arc<PacketGroup>>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DrainEntityPackets {
            connection_id,
            maximum_packets,
            response,
        })
    }

    pub fn register_client_entity(
        &self,
        connection_id: u64,
        create: EntityCreate,
    ) -> Result<EntityBroadcast> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::RegisterClientEntity {
            connection_id,
            create,
            response,
        })
    }

    pub fn apply_client_entity_updates(
        &self,
        connection_id: u64,
        updates: EntityUpdateSet,
    ) -> Result<EntityBroadcast> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ApplyClientEntityUpdates {
            connection_id,
            updates,
            response,
        })
    }

    pub fn destroy_client_entity(
        &self,
        connection_id: u64,
        destroy: EntityDestroy,
    ) -> Result<EntityBroadcast> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DestroyClientEntity {
            connection_id,
            destroy,
            response,
        })
    }

    pub fn entity_stats(&self) -> Result<EntityArenaStats> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::EntityStats { response })
    }

    pub fn entity_type(&self, entity_id: i32) -> Result<Option<EntityType>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::EntityType {
            entity_id,
            response,
        })
    }

    pub fn entity_owner(&self, entity_id: i32) -> Result<Option<u16>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::EntityOwner {
            entity_id,
            response,
        })
    }

    pub fn server_entity_message(
        &self,
        connection: u64,
        target: crate::world::tile_protocol::EntityMessageTarget,
        message: String,
        arguments: Vec<Value>,
    ) -> Result<Option<std::result::Result<Value, String>>> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ServerEntityMessage {
            connection, target, message, arguments, response,
        })
    }

    pub fn connect_wire(&self, packet: crate::world::wiring::ConnectWire) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ConnectWire { packet, response })
    }

    pub fn disconnect_all_wires(&self, packet: crate::world::wiring::DisconnectAllWires) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DisconnectAllWires { packet, response })
    }

    pub fn complete_entity_message(
        &self,
        request_id: [u8; 16],
        responder: u16,
        result: std::result::Result<Value, String>,
    ) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::CompleteEntityMessage {
            request_id, responder, result, response,
        })
    }

    pub fn native_combat(&self, operation: u32, payload: Value) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::NativeCombat { operation, request: payload, response })
    }

    pub fn apply_server_entity_damage(
        &self,
        entity_id: i32,
        amount: f32,
    ) -> Result<EntityDamageResult> {
        request(&self.sender, COMMAND_TIMEOUT, |response| {
            WorldCommand::ApplyServerEntityDamage { entity_id, amount, response }
        })
    }

    // --- Non-blocking variants for the network hot path -------------------
    pub async fn set_client_entity_interest_async(
        &self,
        connection_id: u64,
        center: Vec2<f32>,
        radius: f32,
        window: Option<[i32; 4]>,
        player_entity_id: Option<i32>,
        combat_protected: bool,
    ) -> Result<()> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetClientEntityInterest {
            connection_id,
            center,
            radius,
            window,
            player_entity_id,
            combat_protected,
            response,
        }).await
    }    pub async fn client_sector_updates_async(&self, positions: Vec<SectorPos>, connection_id: u64, sectors: std::collections::BTreeSet<SectorPos>) -> Result<Vec<PacketGroup>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SectorTileUpdates {
            positions,
            viewer: Some((connection_id, sectors)),
            response,
        }).await
    }    pub async fn entity_type_async(&self, entity_id: i32) -> Result<Option<EntityType>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::EntityType {
            entity_id,
            response,
        }).await
    }    pub async fn damage_tiles_async(&self, damage: DamageTileGroup) -> Result<Vec<TileDamageResult>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::DamageTiles { request: damage, response }).await
    }    pub async fn modify_tiles_async(&self, request_value: ModifyTileList) -> Result<Vec<PositionedTileModification>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ModifyTiles {
            request: request_value,
            response,
        }).await
    }    pub async fn server_entity_message_async(
        &self,
        connection: u64,
        target: crate::world::tile_protocol::EntityMessageTarget,
        message: String,
        arguments: Vec<Value>,
    ) -> Result<Option<std::result::Result<Value, String>>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ServerEntityMessage {
            connection, target, message, arguments, response,
        }).await
    }    pub async fn flush_async(&self) -> Result<usize> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::Flush { response }).await
    }    pub async fn world_info_async(&self) -> Result<WorldInfo> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::WorldInfo { response }).await
    }    pub async fn apply_client_entity_updates_async(&self, connection_id: u64, updates: EntityUpdateSet) -> Result<EntityBroadcast> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ApplyClientEntityUpdates {
            connection_id, updates, response,
        }).await
    }

    pub async fn player_position_async(&self, connection_id: u64) -> Result<Option<[f32; 2]>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::PlayerPosition { connection_id, response }).await
    }

    pub async fn entity_owner_async(&self, entity_id: i32) -> Result<Option<u16>> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::EntityOwner { entity_id, response }).await
    }

    pub async fn native_combat_async(&self, operation: u32, payload: Value) -> Result<bool> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::NativeCombat { operation, request: payload, response }).await
    }

    pub async fn server_combat_async(&self, input: crate::combat::ServerCombatInput) -> Result<()> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ServerCombat { input, response }).await
    }

    pub async fn is_server_creature_async(&self, entity_id: i32) -> Result<bool> {
        request_async(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::IsServerCreature { entity_id, response }).await
    }

    pub fn server_combat(&self, input: crate::combat::ServerCombatInput) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ServerCombat { input, response })
    }

    pub fn is_server_creature(&self, entity_id: i32) -> Result<bool> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::IsServerCreature { entity_id, response })
    }

    pub fn set_client_entity_interest(
        &self,
        connection_id: u64,
        center: Vec2<f32>,
        radius: f32,
        window: Option<[i32; 4]>,
        player_entity_id: Option<i32>,
    ) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SetClientEntityInterest {
            connection_id,
            center,
            radius,
            window,
            player_entity_id,
            combat_protected: false,
            response,
        })
    }

    pub fn spawn_monster(
        &self,
        archetype: impl Into<String>,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnMonster {
            archetype: archetype.into(),
            seed,
            position,
            response,
        })
    }

    pub fn spawn_npc(
        &self,
        archetype: impl Into<String>,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnNpc {
            archetype: archetype.into(),
            seed,
            position,
            response,
        })
    }

    pub fn spawn_client_entity(&self, spawn: crate::entity::client_spawn::ClientSpawn) -> Result<()> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::SpawnClientEntity { spawn, response })
    }

    pub fn server_entity_stats(&self) -> Result<EntityRuntimeStats> {
        request(&self.sender, COMMAND_TIMEOUT, |response| WorldCommand::ServerEntityStats { response })
    }

    pub fn world_step_snapshot(&self) -> u64 {
        self.world_step.load(Ordering::Relaxed)
    }

    pub fn shutdown(&self) -> Result<WorldSnapshot> {
        if !self.has_join_handle()? {
            return Err(anyhow!("Rust World owner is already stopped"));
        }
        // A failed persistence flush leaves the actor alive so the caller can
        // inspect the error, repair storage, and retry instead of silently
        // discarding dirty authoritative state.
        let snapshot = request(&self.sender, COMMAND_TIMEOUT, |response| {
            WorldCommand::Shutdown { response }
        })?;
        self.finish_thread(COMMAND_TIMEOUT)?;
        Ok(snapshot)
    }

    fn has_join_handle(&self) -> Result<bool> {
        Ok(self
            .join
            .lock()
            .map_err(|_| anyhow!("Rust World join handle lock poisoned"))?
            .is_some())
    }

    fn finish_thread(&self, timeout: Duration) -> Result<()> {
        let join = self
            .join
            .lock()
            .map_err(|_| anyhow!("Rust World join handle lock poisoned"))?
            .take();
        let Some(join) = join else {
            return Ok(());
        };
        let stopped = self
            .stopped
            .lock()
            .map_err(|_| anyhow!("Rust World stop receiver lock poisoned"))?;
        match stopped.recv_timeout(timeout) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => join
                .join()
                .map_err(|_| anyhow!("Rust World owner thread panicked")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::error!(
                    timeout_ms = timeout.as_millis(),
                    "Rust World owner did not stop before the shutdown deadline; detaching thread"
                );
                drop(join);
                Err(anyhow!(
                    "Rust World owner did not stop before the shutdown deadline"
                ))
            }
        }
    }
}

impl Drop for WorldActor {
    fn drop(&mut self) {
        let has_join = self
            .join
            .get_mut()
            .map(|join| join.is_some())
            .unwrap_or(false);
        if !has_join {
            return;
        }
        let (response, _) = mpsc::channel();
        let response = Responder::Sync(response);
        if let Err(error) = send_command(
            &self.sender,
            WorldCommand::Shutdown { response },
            DROP_TIMEOUT,
        ) {
            tracing::warn!(%error, "failed to request Rust World shutdown during drop");
        }
        // This is the final handle. Closing the queue guarantees the owner can
        // leave its receive loop and run the final persistence attempt even if
        // the explicit Shutdown command returned an error.
        self.sender.close();
        if let Err(error) = self.finish_thread(DROP_TIMEOUT) {
            tracing::warn!(%error, "Rust World owner detached during drop");
        }
    }
}

/// Reply slot of a World command. The World owner thread never blocks on
/// it: `Sync` is a std channel, `Async` a bounded(1) async channel that the
/// network task awaits without parking a runtime worker.
pub(crate) enum Responder<T> {
    Sync(mpsc::Sender<Result<T>>),
    Async(async_channel::Sender<Result<T>>),
}

impl<T> Responder<T> {
    pub(crate) fn send(&self, value: Result<T>) -> std::result::Result<(), ()> {
        match self {
            Self::Sync(sender) => sender.send(value).map_err(|_| ()),
            Self::Async(sender) => sender.try_send(value).map_err(|_| ()),
        }
    }
}

/// Non-blocking request for async network tasks: awaits queue space and the
/// reply instead of `block_in_place` + `thread::sleep` back-off.
async fn request_async<T>(
    sender: &Sender<WorldCommand>,
    timeout: Duration,
    command: impl FnOnce(Responder<T>) -> WorldCommand,
) -> Result<T> {
    let (response_sender, response_receiver) = async_channel::bounded(1);
    let command = command(Responder::Async(response_sender));
    let exchange = async move {
        if sender.send(command).await.is_err() {
            return Err(anyhow!("Rust World owner command queue is closed"));
        }
        match response_receiver.recv().await {
            Ok(reply) => reply,
            Err(_) => Err(anyhow!("Rust World owner stopped before replying")),
        }
    };
    let deadline = async move {
        crate::runtime::sleep(timeout).await;
        Err(anyhow!("Rust World owner did not reply within {} ms", timeout.as_millis()))
    };
    futures_lite::future::or(exchange, deadline).await
}

fn request<T>(
    sender: &Sender<WorldCommand>,
    timeout: Duration,
    command: impl FnOnce(Responder<T>) -> WorldCommand,
) -> Result<T> {
    let (response_sender, response_receiver) = mpsc::channel();
    let command = command(Responder::Sync(response_sender));
    // World commands are synchronous request/response. When the caller is an
    // async network task, tell the runtime this worker is about to block so
    // other connections keep being served while one World is busy.
    crate::runtime::blocking(move || -> Result<T> {
        send_command(sender, command, timeout)?;
        response_receiver
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => anyhow!(
                    "Rust World owner did not reply within {} ms",
                    timeout.as_millis()
                ),
                mpsc::RecvTimeoutError::Disconnected => {
                    anyhow!("Rust World owner stopped before replying")
                }
            })?
    })
}

fn send_command(
    sender: &Sender<WorldCommand>,
    mut command: WorldCommand,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match sender.try_send(command) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Closed(_)) => {
                return Err(anyhow!("Rust World owner command queue is closed"));
            }
            Err(TrySendError::Full(returned)) => {
                command = returned;
                if Instant::now() >= deadline {
                    return Err(anyhow!(
                        "Rust World owner command queue remained full for {} ms",
                        timeout.as_millis()
                    ));
                }
                thread::sleep(QUEUE_RETRY_DELAY);
            }
        }
    }
}

fn detach_client_with_provider(
    world: &mut RustWorldRuntime,
    mut provider: Option<&mut ProviderWorldHandle>,
    connection_id: u64,
) -> Result<EntityBroadcast> {
    let mirrored_players = if provider.is_some() {
        world.host_client_mirror_ids(connection_id)?
    } else {
        Vec::new()
    };
    if let Some(native) = provider.as_deref_mut() {
        for entity_id in mirrored_players {
            if native.entity_exists(world, entity_id)? {
                native.remove_entity(world, entity_id, false)
                    .with_context(|| format!(
                        "Player {entity_id} checkpoint/native cleanup failed before Rust detach"
                    ))?;
            }
        }
    }
    let broadcast=world.detach_client(connection_id)?;
    if let Some(native)=provider {native.forget_client(connection_id);}
    Ok(broadcast)
}

fn register_client_entity_with_provider(
    world: &mut RustWorldRuntime,
    provider: Option<&mut ProviderWorldHandle>,
    connection_id: u64,
    create: EntityCreate,
) -> Result<EntityBroadcast> {
    if !matches!(create.entity_type, EntityType::Player | EntityType::Projectile) || provider.is_none() {
        return world.register_client_entity(connection_id, create);
    }

    let provider = provider.expect("checked above");
    // Stage the non-authoritative native mirror first. If authoritative Rust
    // validation rejects the EntityCreate, immediately roll the mirror back.
    provider.load_player_slave(world, &create, connection_id)?;
    let entity_id = create.entity_id;
    match world.register_client_entity(connection_id, create) {
        Ok(broadcast) => {provider.commit_player(world,entity_id)?;Ok(broadcast)},
        Err(error) => {
            if let Err(rollback_error) = provider.remove_entity(world, entity_id, false) {
                return Err(error.context(format!(
                    "native Player mirror rollback also failed: {rollback_error:#}"
                )));
            }
            Err(error)
        }
    }
}

fn apply_client_updates_with_provider(
    world: &mut RustWorldRuntime,
    mut provider: Option<&mut ProviderWorldHandle>,
    connection_id: u64,
    updates: EntityUpdateSet,
) -> Result<EntityBroadcast> {
    let connection = u16::try_from(connection_id)
        .context("client connection id exceeds Vanilla u16 range")?;
    if updates.for_connection != connection {
        return world.apply_client_entity_updates(connection_id, updates);
    }

    if let Some(native) = provider.as_deref_mut() {
        // Only the faithful Player slave is admitted in this RC2 slice. Other
        // client-owned opaque entities remain Rust-routed until their original
        // Vanilla class is explicitly brought up.
        for (entity_id, delta) in &updates.deltas {
            if matches!(world.entity_type(*entity_id), Some(EntityType::Player | EntityType::Projectile))
                && world.entity_owner(*entity_id) == Some(connection)
                && native.entity_exists(world, *entity_id)?
            {
                native.apply_entity_delta(world, *entity_id, delta)?;
            }
        }
    }
    world.apply_client_entity_updates(connection_id, updates)
}

fn destroy_client_entity_with_provider(
    world: &mut RustWorldRuntime,
    provider: Option<&mut ProviderWorldHandle>,
    connection_id: u64,
    destroy: EntityDestroy,
) -> Result<EntityBroadcast> {
    if world.entity_owner(destroy.entity_id) != Some(u16::try_from(connection_id)?) {
        bail!("EntityDestroy sender does not own the entity");
    }
    let mirrored_player = matches!(world.entity_type(destroy.entity_id), Some(EntityType::Player | EntityType::Projectile));
    let mut provider = provider;
    if mirrored_player {
        if let Some(native) = provider.as_deref_mut() {
            native.validate_player_destroy(destroy.entity_id,destroy.death)?;
            if native.entity_exists(world, destroy.entity_id)? && !destroy.final_net_state.is_empty() {
                native.apply_entity_delta(world, destroy.entity_id, &destroy.final_net_state)?;
            }
        }
    }

    let entity_id = destroy.entity_id;
    if mirrored_player {
        if let Some(native) = provider.as_deref_mut() {
            if native.entity_exists(world, entity_id)? {
                native.remove_entity(world, entity_id, false)
                    .with_context(|| format!(
                        "Player {entity_id} checkpoint/native cleanup failed before Rust removal"
                    ))?;
            }
        }
    }
    world.destroy_client_entity(connection_id, destroy)
}

fn actor_loop(
    mut world: RustWorldRuntime,
    receiver: Receiver<WorldCommand>,
    queue_capacity: usize,
    world_step: Arc<AtomicU64>,
    engine: EngineConfig,
    metrics_api: Option<crate::api::metrics::MetricsApi>,
    mut host_world: Option<ProviderWorldHandle>,
    mut gameplay_lua: Option<WorldGameplayLuaRuntime>,
) {
    let mut clean_shutdown = false;
    let mut tick_scheduler = WorldTickScheduler::new(&engine);
    let mut next_tick = Instant::now() + tick_scheduler.tick_interval();
    let mut next_metrics_log = Instant::now() + LIVE_METRICS_INTERVAL;
    let metrics_publish_interval = Duration::from_millis(engine.metrics_publish_interval_millis);
    let stall_threshold = Duration::from_secs_f64(engine.tick_stall_threshold_millis / 1_000.0);
    let mut next_metrics_publish = Instant::now() + metrics_publish_interval;
    let stage_interval = Duration::from_millis(engine.storage_stage_interval_millis.max(100));
    let mut next_stage = Instant::now() + stage_interval;
    let mut turn = CommandTurn::default();
    let mut catchup = CatchupBudget::default();
    'world_loop: loop {
        if Instant::now() >= next_stage {
            if let Some(native) = host_world.as_mut() {
                if let Err(error) = native.persist(&mut world) { tracing::error!(error = %format!("{error:#}"), "native checkpoint failed; previous state retained"); }
            }
            if let Err(error) = world.stage_persistence() { tracing::error!(%error, "staging World checkpoint failed; state retained"); }
            next_stage = Instant::now() + stage_interval;
        }
        let command = if world.has_attached_clients() {
            let now = Instant::now();
            if crate::universe::settings::UniverseSettings::is_paused() {
                // WorldServerThread::update while paused: client packets are
                // still handled, the World does not advance.
                tick_scheduler.reset_idle(now);
                catchup = CatchupBudget::default();
                next_tick = now + tick_scheduler.tick_interval();
            }
            if now >= next_tick && turn.over(now) {
                world.record_scheduler_lag(now.saturating_duration_since(next_tick));
                let mut ticks = 0usize;
                let mut last_tick = Duration::ZERO;
                // Waiting commands (a client joining, packets) are handled
                // between catch-up ticks, as WorldServerThread handles them
                // between updates: a run of slow ticks must not hold them.
                while Instant::now() >= next_tick && catchup.0 + ticks < MAX_LIVE_TICK_CATCHUP
                    && (ticks == 0 || receiver.is_empty()) {
                    let tick_started = Instant::now();
                    let result = advance_world(&mut world, 1, gameplay_lua.as_mut(), host_world.as_mut());
                    let tick_elapsed = tick_started.elapsed();
                    last_tick = tick_elapsed;
                    if let Err(error) = result {
                        tracing::error!(error = %format!("{error:#}"), world = %world.world_id(), "live Rust World tick failed; stopping World owner");
                        break 'world_loop;
                    }
                    world_step.store(world.world_step(), Ordering::Relaxed);
                    next_tick += tick_scheduler.tick_interval();
                    ticks += 1;

                    if tick_elapsed >= stall_threshold {
                        world.record_tick_stall();
                        let snapshot = world.performance_stats(
                            queue_capacity,
                            receiver.len(),
                            tick_scheduler.current_tps(),
                        );
                        if let Some(api) = metrics_api.as_ref() {
                            let mut phases = snapshot.phases.clone();
                            phases.sort_by(|a, b| {
                                b.last_milliseconds
                                    .partial_cmp(&a.last_milliseconds)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            });
                            api.record_world_stall(crate::api::metrics::WorldStallEvent {
                                timestamp_utc: crate::runtime::utc_now_rfc3339(),
                                world: snapshot.world.clone(),
                                world_step: snapshot.world_step,
                                tick_milliseconds: tick_elapsed.as_secs_f64() * 1_000.0,
                                budget_milliseconds: 1_000.0 / tick_scheduler.current_tps().max(1.0),
                                target_tps: tick_scheduler.current_tps(),
                                scheduler_lag_milliseconds: snapshot.last_scheduler_lag_milliseconds,
                                queue_depth: snapshot.queue_depth,
                                attached_clients: snapshot.attached_clients,
                                entities: snapshot.entities,
                                phases,
                            });
                        }
                        let slowest = snapshot
                            .phases
                            .iter()
                            .max_by(|a, b| {
                                a.last_milliseconds
                                    .partial_cmp(&b.last_milliseconds)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            });
                        tracing::warn!(
                            world = %snapshot.world,
                            world_step = snapshot.world_step,
                            tick_ms = tick_elapsed.as_secs_f64() * 1_000.0,
                            budget_ms = 1_000.0 / tick_scheduler.current_tps().max(1.0),
                            scheduler_lag_ms = snapshot.last_scheduler_lag_milliseconds,
                            queue_depth = snapshot.queue_depth,
                            slowest_phase = slowest.map_or("<none>", |phase| phase.phase.as_str()),
                            slowest_phase_ms = slowest.map_or(0.0, |phase| phase.last_milliseconds),
                            "Rust World slow tick captured by MetricsAPI"
                        );
                    }
                }
                let extra = if catchup.0 == 0 { ticks.saturating_sub(1) } else { ticks };
                if extra > 0 {
                    world.record_catchup_ticks(extra);
                }
                let after_ticks = Instant::now();
                if catchup.finish(ticks, after_ticks >= next_tick) {
                    let interval_nanos = tick_scheduler.tick_interval().as_nanos().max(1);
                    let debt_nanos = after_ticks.saturating_duration_since(next_tick).as_nanos();
                    let dropped = u64::try_from(debt_nanos / interval_nanos + 1).unwrap_or(u64::MAX);
                    world.record_catchup_limit(dropped);
                    next_tick = after_ticks + tick_scheduler.tick_interval();
                    tracing::warn!(
                        world = %world.world_id(),
                        dropped_tick_debt = dropped,
                        "Rust World tick catch-up limit reached; stale wall-clock debt discarded"
                    );
                }

                let control_now = Instant::now();
                if tick_scheduler.observation_due(control_now) {
                    let observed_p95 = world.p95_tick_milliseconds();
                    if let Some(adjustment) = tick_scheduler.observe(observed_p95, control_now) {
                        catchup = CatchupBudget::default();
                        next_tick = control_now + tick_scheduler.tick_interval();
                        tracing::warn!(
                            world = %world.world_id(),
                            previous_tps = adjustment.previous_tps,
                            target_tps = adjustment.current_tps,
                            p95_tick_ms = adjustment.observed_tick_milliseconds,
                            observed_utilisation_percent = adjustment.observed_utilisation * 100.0,
                            "Rust World adaptive tick throttle adjusted local clock"
                        );
                    }
                }

                let metrics_now = Instant::now();
                let publish_due = metrics_now >= next_metrics_publish;
                let log_due = metrics_now >= next_metrics_log;
                if publish_due || log_due {
                    let metrics = world.performance_stats(
                        queue_capacity,
                        receiver.len(),
                        tick_scheduler.current_tps(),
                    );
                    if publish_due {
                        if let Some(api) = metrics_api.as_ref() {
                            api.publish_world(metrics.clone());
                        }
                        next_metrics_publish = metrics_now + metrics_publish_interval;
                    }
                    if log_due {
                        tracing::info!(
                            world = %metrics.world,
                            world_step = metrics.world_step,
                            clients = metrics.attached_clients,
                            entities = metrics.entities,
                            players = metrics.player_entities,
                            tick_ms = metrics.last_tick_milliseconds,
                            p95_tick_ms = metrics.p95_tick_milliseconds,
                            scheduler_lag_ms = metrics.last_scheduler_lag_milliseconds,
                            max_scheduler_lag_ms = metrics.maximum_scheduler_lag_milliseconds,
                            catchup_limit_hits = metrics.catchup_limit_hits,
                            dropped_tick_debt = metrics.dropped_tick_debt,
                            tick_utilisation_percent = metrics.last_tick_utilisation * 100.0,
                            p95_tick_utilisation_percent = metrics.p95_tick_utilisation * 100.0,
                            queue_depth = metrics.queue_depth,
                            queue_high_water = metrics.queue_high_water,
                            entity_updates = metrics.entity_update_events,
                            entity_rejections = metrics.entity_rejected_events,
                            "Rust World live summary"
                        );
                        next_metrics_log = metrics_now + LIVE_METRICS_INTERVAL;
                    }
                }
                turn.begin(receiver.len(), Instant::now(), last_tick, tick_scheduler.tick_interval());
                continue;
            }

            match receiver.try_recv() {
                Ok(command) => {
                    turn.command();
                    Some(command)
                }
                Err(TryRecvError::Closed) => None,
                Err(TryRecvError::Empty) => {
                    turn.empty(now);
                    if now >= next_tick {
                        // The clients' turn after a slow tick: the next
                        // packet follows within microseconds.
                        thread::yield_now();
                    } else {
                        thread::sleep((next_tick - now).min(LIVE_TICK_POLL));
                    }
                    continue;
                }
            }
        } else {
            let now = Instant::now();
            tick_scheduler.reset_idle(now);
            catchup = CatchupBudget::default();
            next_tick = now + tick_scheduler.tick_interval();
            next_metrics_log = now + LIVE_METRICS_INTERVAL;
            next_metrics_publish = now + metrics_publish_interval;
            if let Some(api) = metrics_api.as_ref() {
                api.publish_world(world.performance_stats(
                    queue_capacity,
                    receiver.len(),
                    tick_scheduler.current_tps(),
                ));
            }
            crate::runtime::recv_blocking(&receiver).ok()
        };
        let Some(command) = command else { break; };
        let callback_name = command.callback_name();
        let command_started = Instant::now();
        world.observe_queue_depth(receiver.len().saturating_add(1));
        let mut callback = crate::diagnostics::callback_scope(
            "world",
            callback_name,
            world.world_id().to_string(),
        );
        let mut stop_after_command = false;
        let succeeded = match command {
            WorldCommand::Execute { action } => {
                action(&mut world);
                callback.finish_ok();
                true
            }
            WorldCommand::GetProperty { key, response } => {
                let _ = response.send(Ok(world.kernel_property(&key)));
                callback.finish_ok();
                true
            }
            WorldCommand::SetProperty { key, value, response } => {
                let _ = response.send(Ok(world.set_property(key, value)));
                callback.finish_ok();
                true
            }
            WorldCommand::RemoveProperty { key, response } => {
                let _ = response.send(Ok(world.remove_property(&key)));
                callback.finish_ok();
                true
            }
            WorldCommand::ScheduleTimer {
                label,
                after_steps,
                repeat_every_steps,
                response,
            } => {
                let result = world.schedule_timer(label, after_steps, repeat_every_steps);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::CancelTimer { timer_id, response } => {
                let _ = response.send(Ok(world.cancel_timer(timer_id)));
                callback.finish_ok();
                true
            }
            WorldCommand::Advance { steps, response } => {
                let result = advance_world(&mut world, steps, gameplay_lua.as_mut(), host_world.as_mut());
                if result.is_ok() {
                    world_step.store(world.world_step(), Ordering::Relaxed);
                }
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::Snapshot { response } => {
                let result = world.snapshot();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetClockScale { scale, response } => {
                let result = world.set_clock_scale(scale);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetSpawn {
                position,
                respawn_in_world,
                response,
            } => {
                let result = world.set_spawn(position, respawn_in_world);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::WeatherSnapshot { response } => {
                let result = world.weather_snapshot();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetWeatherOverride { weather, duration_ticks, response } => {
                let result = world.set_weather_override(&weather, duration_ticks);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::WeatherNetState { response } => {
                let result = world.weather_net_state();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::Sector { position, response } => {
                let result = world.sector(position);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SectorTileUpdates { positions, viewer, response } => {
                if let Some((connection_id, sectors)) = viewer { world.set_client_sectors(connection_id, sectors); }
                let result = world.sector_tile_updates(&positions);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetTile {
                sector_position,
                tile_index,
                tile,
                response,
            } => {
                let result = world.set_tile(sector_position, tile_index, tile);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetDungeonGravity { dungeon_id, gravity, response } => {
                let result = world.set_dungeon_gravity(dungeon_id, gravity);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetDungeonBreathable { dungeon_id, breathable, response } => {
                let result = world.set_dungeon_breathable(dungeon_id, breathable);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SetDungeonProtected { dungeon_id, protected, response } => {
                let result = world.set_dungeon_protected(dungeon_id, protected);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ProtectRegion { first, second, dungeon_id, response } => {
                let result = world.protect_region(first, second, dungeon_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ProtectionAt { position, response } => {
                let result = world.protection_at(position);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::DamageTiles { request: damage, response } => {
                let result = world.damage_tiles(damage);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ModifyTiles { request: modification, response } => {
                let result = world.modify_tiles(modification);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::CollectLiquid { request: collection, response } => {
                let result = world.collect_liquid(collection);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnClientItemDrop { connection_id, drop, response } => {
                let result = world.spawn_client_item_drop(connection_id, drop);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnItemDrop { descriptor, position, velocity, eternal, intangible_time, response } => {
                let result = world.spawn_item_drop(&descriptor, position, velocity, eternal, intangible_time);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::PickupItemDrop { connection_id, entity_id, player_uuid, player_entity_id, response } => {
                let result = world.pickup_item_drop(connection_id, entity_id, &player_uuid, player_entity_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::PickupItemDropById { connection_id, drop_id, player_uuid, player_entity_id, response } => {
                let result = world.pickup_item_drop_by_id(connection_id, drop_id, &player_uuid, player_entity_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::RemoveItemDrop { drop_id, response } => {
                let result = world.remove_item_drop(drop_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnContainerObject { container_id, response } => {
                let result = world.spawn_container_object(container_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnPlacedContainerObject { container_id, response } => {
                let result = world.spawn_placed_container_object(container_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::RefreshContainer { container_id, response } => {
                let result = world.refresh_container_wire(container_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::FindValidObjectOrientation { position, direction_affinity, orientations, response } => {
                let result = world.find_valid_object_orientation(position, direction_affinity, &orientations);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnObject { object_id, response } => {
                let result = world.spawn_object(object_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::HarvestObject { entity_id, response } => {
                let result = world.harvest_object(entity_id);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::InteractObject { entity_id, source_id, source_position, interact_position, response } => {
                let result = world.interact_object_from(gameplay_lua.as_mut(), entity_id, source_id, source_position, interact_position);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::Flush { response } => {
                if let Some(lua) = gameplay_lua.as_mut() { world.sync_entity_script_storage(lua); }
                let result = world.flush();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ClientSnapshot { player_start, response } => {
                let result = world.client_snapshot(player_start);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok(); let _ = response.send(result); succeeded
            }
            WorldCommand::WorldInfo { response } => {
                let result = world.world_info();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::StorageStats { response } => {
                let result = world.storage_stats();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::PerformanceStats { response } => {
                let result = Ok(world.performance_stats(queue_capacity, receiver.len(), tick_scheduler.current_tps()));
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::AttachClient { connection_id, response } => {
                let was_empty = !world.has_attached_clients();
                let result = (|| {
                    if let Some(native)=host_world.as_mut() {native.attach_client(connection_id)?;}
                    world.attach_client(connection_id)
                })();
                if was_empty && result.is_ok() {
                    catchup = CatchupBudget::default();
                    next_tick = Instant::now() + tick_scheduler.tick_interval();
                }
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::DetachClient { connection_id, response } => {
                if let (Some(lua), Ok(owner)) = (gameplay_lua.as_mut(), u16::try_from(connection_id)) {
                    lua.fail_remote_messages_for(owner);
                }
                let result = detach_client_with_provider(
                    &mut world,
                    host_world.as_mut(),
                    connection_id,
                );
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::DrainEntityPackets { connection_id, maximum_packets, response } => {
                let result = world.drain_entity_packets(connection_id, maximum_packets);
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::RegisterClientEntity { connection_id, create, response } => {
                let result = register_client_entity_with_provider(
                    &mut world,
                    host_world.as_mut(),
                    connection_id,
                    create,
                );
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ApplyClientEntityUpdates { connection_id, updates, response } => {
                let result = apply_client_updates_with_provider(
                    &mut world,
                    host_world.as_mut(),
                    connection_id,
                    updates,
                );
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::DestroyClientEntity { connection_id, destroy, response } => {
                let result = destroy_client_entity_with_provider(
                    &mut world,
                    host_world.as_mut(),
                    connection_id,
                    destroy,
                );
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::EntityStats { response } => {
                let result = Ok(world.entity_stats());
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::EntityType { entity_id, response } => {
                let result = Ok(world.entity_type(entity_id));
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::PlayerPosition { connection_id, response } => {
                let result = Ok(world.client_player_position(connection_id).map(|p| [p.x, p.y]));
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::EntityOwner { entity_id, response } => {
                let result = Ok(world.entity_owner(entity_id));
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::ServerEntityMessage { connection, target, message, arguments, response } => {
                let result = match gameplay_lua.as_mut() {
                    Some(lua) => world.client_entity_message(lua, connection, &target, &message, &arguments),
                    None => Ok(None),
                };
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ConnectWire { packet, response } => {
                let result = world.connect_wire(gameplay_lua.as_mut(), packet);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::DisconnectAllWires { packet, response } => {
                let result = world.disconnect_all_wires(gameplay_lua.as_mut(), packet);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::CompleteEntityMessage { request_id, responder, result, response } => {
                let completed = gameplay_lua.as_mut()
                    .is_some_and(|lua| lua.complete_remote_message(&request_id, responder, result));
                let result = Ok(completed);
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::NativeCombat { operation, request, response } => {
                let result = if let Some(native) = host_world.as_mut() {
                    native.combat(&mut world, operation, &request, gameplay_lua.as_mut())
                } else { Ok(false) };
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ApplyServerEntityDamage { entity_id, amount, response } => {
                let result = world.apply_server_entity_damage(entity_id, amount);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ServerCombat { input, response } => {
                let result = world.server_combat(gameplay_lua.as_mut(), input);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::IsServerCreature { entity_id, response } => {
                let result = Ok(world.is_server_creature(entity_id));
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::SetClientEntityInterest {
                connection_id,
                center,
                radius,
                window,
                player_entity_id,
                combat_protected,
                response,
            } => {
                let result = world.set_client_entity_interest(connection_id, center, radius, window, player_entity_id);
                if result.is_ok() {world.set_client_combat_protected(connection_id,combat_protected);}
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnMonster { archetype, seed, position, response } => {
                let result = if let Some(native) = host_world.as_mut() {
                    native.spawn_monster(&mut world, &archetype, seed, position)
                } else { world.spawn_monster(&archetype, seed, position) };
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnNpc { archetype, seed, position, response } => {
                let result = world.spawn_npc(&archetype, seed, position);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::SpawnClientEntity { spawn, response } => {
                let result = world.spawn_client_entity(spawn);
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                let _ = response.send(result);
                succeeded
            }
            WorldCommand::ServerEntityStats { response } => {
                let result = Ok(world.server_entity_stats());
                finish_callback(&mut callback, &result);
                let _ = response.send(result);
                true
            }
            WorldCommand::Shutdown { response } => {
                let result = (|| {
                    if let Some(native) = host_world.as_mut() { native.persist(&mut world)?; }
                    if let Some(lua) = gameplay_lua.as_mut() { world.sync_entity_script_storage(lua); }
                    world.shutdown()
                })();
                finish_callback(&mut callback, &result);
                let succeeded = result.is_ok();
                stop_after_command = succeeded;
                clean_shutdown = succeeded;
                let _ = response.send(result);
                succeeded
            }
        };
        world.record_command(command_started, succeeded);
        if stop_after_command {
            break;
        }
    }

    // A disconnected command handle should not bypass persistence. This also
    // gives Drop one final best-effort flush if its explicit shutdown command
    // failed and the last sender subsequently disappeared.
    if !clean_shutdown {
        if let Some(native) = host_world.as_mut() {
            if let Err(error) = native.persist(&mut world) { tracing::error!(%error, "native emergency checkpoint failed"); }
        }
        if let Err(error) = world.shutdown() {
            tracing::error!(%error, world = %world.world_id(), "Rust World owner exited without a clean persistence flush");
        }
    }
    // An unloaded World no longer counts as running.
    if let Some(api) = metrics_api.as_ref() { api.remove_world(&world.world_id().to_string()); }
}

fn finish_callback<T>(
    callback: &mut crate::diagnostics::callback::CallbackGuard,
    result: &Result<T>,
) {
    match result {
        Ok(_) => callback.finish_ok(),
        Err(error) => callback.finish_error(format!("{error:#}")),
    }
}

fn compact_thread_name(world_id: &str) -> String {
    let mut name = world_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(32)
        .collect::<String>();
    if name.is_empty() {
        name.push_str("unnamed");
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::InstanceWorldId;
    use serde_json::json;

    #[test]
    fn actor_serializes_world_mutation_and_reports_utilisation() {
        let actor = WorldActor::spawn(
            WorldId::Instance(InstanceWorldId {
                instance: "actor-test".into(),
                uuid_hex: None,
                level: None,
            }),
            32,
        )
        .unwrap();
        actor.set_property("answer", json!(42)).unwrap();
        actor.schedule_timer("test", 1, None).unwrap();
        let events = actor.advance(1).unwrap();
        assert!(events
            .iter()
            .any(|event| matches!(event, WorldEvent::TimerFired { .. })));
        let metrics = actor.performance_stats().unwrap();
        assert_eq!(metrics.measured_tick_steps, 1);
        assert!(metrics.average_tick_utilisation >= 0.0);
        let snapshot = actor.shutdown().unwrap();
        assert_eq!(snapshot.properties.get("answer"), Some(&json!(42)));
    }
}

fn advance_world(world: &mut RustWorldRuntime, steps: u64,
    mut lua: Option<&mut WorldGameplayLuaRuntime>, mut native: Option<&mut ProviderWorldHandle>) -> Result<Vec<WorldEvent>> {
    if native.is_none() || steps == 0 { return world.advance_with_gameplay_lua(steps, lua); }
    let mut events = Vec::new();
    for _ in 0..steps {
        events.extend(world.advance_with_gameplay_lua(1, lua.as_deref_mut())?);
        native.as_deref_mut().unwrap().tick(world, 1, lua.as_deref_mut())?;
    }
    Ok(events)
}
