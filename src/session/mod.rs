pub mod teams;
use crate::{
    game::SectorPos,
    item::{
        ActiveItemHand, ActiveItemRegistry, ActiveItemRuntime, PlayerInventoryReconcileReport,
        PlayerInventoryService, PlayerInventorySlot, PlayerInventoryWireState,
    },
    root::ItemDescriptor,
    network::link::ClientAddress,
    network::protocol::{
    data_stream::DataWriter, packets::{ShipChunk, ShipUpgrades}, HandshakeState, PacketGroup, PacketType,
    },
    world::client_state::{ClientWindow, WorldClientState},
};
use crate::worldgen::celestial_master::CelestialCoord;
use crate::universe::system_world::SystemLocation;
use crate::network::warp::OrbitWarp;
use anyhow::{bail, Context, Result};
use async_channel::Sender;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub type ConnectionId = u64;
const MAX_CLIENT_CONNECTION_ID: u64 = 32_767;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectorSubscriptionDelta {
    pub entered: Vec<SectorPos>,
    pub left: Vec<SectorPos>,
    pub active: usize,
}

#[derive(Debug, Clone)]
pub enum SessionCommand {
    Packet(Arc<PacketGroup>),
    /// A packet about one World (an EntityMessage reply): the writer drops
    /// it if the client has left that World by the time it is sent, as the
    /// Vanilla client resets its pending requests on WorldStop.
    WorldPacket(String, Arc<PacketGroup>),
    EnterWorld(String),
    Disconnect(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpectatorMode {
    pub enabled: bool,
    pub fly_speed: f32,
}

impl Default for SpectatorMode {
    fn default() -> Self {
        Self { enabled: false, fly_speed: 1.0 }
    }
}

#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub connection_id: ConnectionId,
    pub remote: ClientAddress,
    pub player_name: Option<String>,
    pub player_uuid: Option<String>,
    pub species: Option<String>,
    pub account: Option<String>,
    pub handshake_state: HandshakeState,
    pub world: Option<String>,
    pub acknowledged: bool,
    pub administrator: bool,
    /// ServerClientContext::canBecomeAdmin (login account/anonymous policy).
    pub can_become_admin: bool,
    pub ghost: bool,
    /// Player asked for PvP (Vanilla UniverseServer::setPvp); the effective
    /// team also depends on the server and World switches.
    pub pvp: bool,
    pub spectator: SpectatorMode,
    pub permissions: Vec<String>,
    pub client_window: ClientWindow,
    pub client_player_entity_id: i32,
    /// Server-master Player id whose NetElement inventory state has been decoded.
    /// This is intentionally distinct from the last WorldClientState value: the
    /// latter is client metadata and may be zero/stale during entity admission.
    pub semantic_player_entity_id: i32,
    pub client_state_initialized: bool,
    pub streamed_sectors: usize,
    pub sector_transmissions: u64,
    pub ship_chunk_count: usize,
    pub ship_chunk_bytes: usize,
    pub ship_level: u32,
    pub intro_complete: bool,
    pub inventory_wire_initialized: bool,
    pub inventory_revision: u64,
    pub primary_held_item: Option<String>,
    pub secondary_held_item: Option<String>,
}

fn navigation_of(session: &SessionState) -> crate::network::rust_world::ContextNavigation {
    crate::network::rust_world::ContextNavigation {
        orbit: session.orbit_warp.clone(),
        player_world: session.world.clone().unwrap_or_default(),
        ship_coordinate: session.ship_coordinate,
    }
}


#[derive(Debug, Clone)]
struct SessionState {
    remote: ClientAddress,
    player_name: Option<String>,
    player_uuid: Option<String>,
    species: Option<String>,
    account: Option<String>,
    handshake_state: HandshakeState,
    world: Option<String>,
    acknowledged: bool,
    /// FindUniqueEntity requests dropped between two Worlds.
    unanswered_finds: Vec<String>,
    administrator: bool,
    can_become_admin: bool,
    admin_flag: Arc<AtomicBool>,
    lifetime_flag: Arc<AtomicBool>,
    ghost: bool,
    pvp: bool,
    /// Team last sent in ClientContext (`m_teamNetState`); Vanilla's
    /// connect-time team is Friendly.
    team: crate::combat::EntityDamageTeam,
    spectator: SpectatorMode,
    permissions: BTreeSet<String>,
    world_client_state: WorldClientState,
    /// Current Vanilla-style active sector subscription. Sectors are allowed
    /// to leave and later re-enter, in which case they are transmitted again.
    streamed_sectors: BTreeSet<SectorPos>,
    sector_transmissions: u64,
    capability_notices: BTreeMap<String, Instant>,
    /// The ship chunks the client holds (ClientConnect, then every update
    /// sent: `ServerClientContext::m_shipChunks`).
    ship_chunks: Arc<crate::world::vanilla_storage::WorldChunks>,
    ship_sync: ShipSync,
    ship_upgrades: Option<ShipUpgrades>,
    /// ServerClientContext `m_shipCoordinate` / `m_shipLocation` (only the
    /// CelestialCoordinate orbit form of SystemLocation until SystemWorld)
    /// and `m_orbitWarpActionNetState` (the orbit of the ship this Player
    /// is on).
    ship_coordinate: CelestialCoord,
    ship_location: SystemLocation,
    orbit_warp: Option<OrbitWarp>,
    /// The warp action of this Player's own ship (`clientWarpAction`),
    /// given to everyone who boards it.
    ship_warp: Option<OrbitWarp>,
    intro_complete: bool,
    player_inventory_wire: Option<PlayerInventoryWireState>,
    semantic_player_entity_id: i32,
    inventory_revision: u64,
    primary_held_item: Option<String>,
    secondary_held_item: Option<String>,
}

struct ActiveHandRuntime {
    slot: Option<PlayerInventorySlot>,
    owner_entity_id: i32,
    runtime: ActiveItemRuntime,
}

#[derive(Default)]
struct ActiveItemHands {
    primary: Option<ActiveHandRuntime>,
    secondary: Option<ActiveHandRuntime>,
    checkpoint_ticks: u64,
}

struct RetainedActiveItemStorage {
    slot: PlayerInventorySlot,
    expected: ItemDescriptor,
    storage: JsonValue,
}

#[derive(Default)]
struct Inner {
    sessions: Mutex<BTreeMap<ConnectionId, SessionState>>,
    writers: Mutex<BTreeMap<ConnectionId, Sender<SessionCommand>>>,
    next_connection_id: AtomicU64,
    permission_grants: Mutex<BTreeMap<String, BTreeSet<String>>>,
    permission_store_path: Mutex<Option<PathBuf>>,
    entity_message_routes: Mutex<BTreeMap<[u8; 16], (ConnectionId, ConnectionId)>>,
    inventory_service: Mutex<Option<Arc<PlayerInventoryService>>>,
    active_item_registry: Mutex<Option<Arc<ActiveItemRegistry>>>,
    active_items: Mutex<BTreeMap<ConnectionId, ActiveItemHands>>,
    /// ServerClientContext::playerReviveWarp per Player UUID:
    /// (World, SpawnTargetPosition). Persisted like the client context.
    revive_warps: Mutex<BTreeMap<String, (String, [f32; 2])>>,
    revive_store_path: Mutex<Option<PathBuf>>,
    /// ServerClientContext `isAdmin` per Player UUID (the Vanilla
    /// `<uuid>.clientcontext` field), with its store path.
    admin_store: Mutex<(BTreeMap<String, bool>, Option<PathBuf>)>,
    /// ServerClientContext `shipCoordinate` / `systemLocation` per Player
    /// UUID (the Vanilla `<uuid>.clientcontext` fields), with its store path.
    ship_store: Mutex<(BTreeMap<String, JsonValue>, Option<PathBuf>)>,
    /// Vanilla `allowAdminCommands` / `allowAdminCommandsFromAnyone`.
    allow_admin_commands: AtomicBool,
    allow_admin_commands_from_anyone: AtomicBool,
    /// Pending SpawnTargetPosition for the next WorldStart of a connection.
    pending_player_starts: Mutex<BTreeMap<ConnectionId, (String, [f32; 2])>>,
    /// ServerClientContext::playerReturnWarp (World, SpawnTargetPosition).
    return_warps: Mutex<BTreeMap<ConnectionId, (String, [f32; 2])>>,
    teams: Mutex<teams::TeamManager>,
}

/// Whether the client's ship file follows the Flux ship
/// (`ServerClientContext::updateShipChunks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShipSync { Pending, Active, Disabled }

#[derive(Clone)]
pub struct SessionHub {
    inner: Arc<Inner>,
    server_uuid: [u8; 16],
    maximum_connections: usize,
}

impl SessionHub {
    pub fn new(server_uuid: [u8; 16], maximum_connections: usize) -> Self {
        let inner = Inner {
            next_connection_id: AtomicU64::new(1),
            // Vanilla defaults (StarRootLoader): allowAdminCommands = true.
            allow_admin_commands: AtomicBool::new(true),
            ..Inner::default()
        };
        Self {
            inner: Arc::new(inner),
            server_uuid,
            maximum_connections: maximum_connections.max(1),
        }
    }

    pub fn server_uuid(&self) -> [u8; 16] { self.server_uuid }

    pub fn set_inventory_service(&self, service: Arc<PlayerInventoryService>) -> Result<()> {
        *self.inner.inventory_service.lock()
            .map_err(|_| anyhow::anyhow!("inventory service lock poisoned"))? = Some(service);
        Ok(())
    }

    pub fn set_active_item_registry(&self, registry: Arc<ActiveItemRegistry>) -> Result<()> {
        *self.inner.active_item_registry.lock()
            .map_err(|_| anyhow::anyhow!("ActiveItem registry lock poisoned"))? = Some(registry);
        Ok(())
    }

    pub fn player_uuid(&self, id: ConnectionId) -> Result<String> {
        self.inner.sessions.lock()
            .map_err(|_| anyhow::anyhow!("session registry poisoned"))?
            .get(&id)
            .and_then(|session| session.player_uuid.clone())
            .with_context(|| format!("connection {id} has no registered Player UUID"))
    }

    pub fn decode_and_register_player_inventory_wire(
        &self,
        id: ConnectionId,
        player_entity_id: i32,
        first_net_state: &[u8],
    ) -> Result<PlayerInventoryReconcileReport> {
        let service = self.inner.inventory_service.lock()
            .map_err(|_| anyhow::anyhow!("inventory service lock poisoned"))?
            .clone()
            .context("Player inventory service is not installed")?;
        let wire = PlayerInventoryWireState::decode_initial(
            first_net_state,
            service.wire_layout().as_ref(),
        )?;
        self.register_player_inventory_wire(id, player_entity_id, wire)
    }

    pub fn register_player_inventory_wire(
        &self,
        id: ConnectionId,
        player_entity_id: i32,
        wire: PlayerInventoryWireState,
    ) -> Result<PlayerInventoryReconcileReport> {
        let (player_uuid, species, administrator) = {
            let sessions = self.inner.sessions.lock()
                .map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
            (
                session.player_uuid.clone().context("Player inventory wire state arrived before Player UUID")?,
                session.species.clone().context("Player inventory wire state arrived before species")?,
                session.administrator,
            )
        };
        let service = self.inner.inventory_service.lock()
            .map_err(|_| anyhow::anyhow!("inventory service lock poisoned"))?
            .clone()
            .context("Player inventory service is not installed")?;
        let report = service.reconcile_wire_initial(
            &player_uuid,
            &species,
            &wire,
            administrator,
        )?;
        {
            let mut sessions = self.inner.sessions.lock()
                .map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            service.live_inventories().set(&player_uuid, wire.clone());
            session.player_inventory_wire = Some(wire);
            session.semantic_player_entity_id = player_entity_id;
            apply_inventory_report(session, &report);
        }
        self.sync_active_items(id, player_entity_id, &report);
        Ok(report)
    }

    pub fn apply_player_inventory_wire_delta(
        &self,
        id: ConnectionId,
        delta: &[u8],
    ) -> Result<Option<PlayerInventoryReconcileReport>> {
        let (player_uuid, player_entity_id, previous, administrator) = {
            let sessions = self.inner.sessions.lock()
                .map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
            (
                session.player_uuid.clone().context("Player inventory delta arrived before Player UUID")?,
                session.semantic_player_entity_id,
                session.player_inventory_wire.clone().context("Player inventory delta arrived before initial semantic state")?,
                session.administrator,
            )
        };
        let service = self.inner.inventory_service.lock()
            .map_err(|_| anyhow::anyhow!("inventory service lock poisoned"))?
            .clone()
            .context("Player inventory service is not installed")?;
        let mut wire = previous.clone();
        if !wire.apply_player_net_state(delta, service.wire_layout().as_ref())? {
            return Ok(None);
        }
        let report = service.reconcile_wire_update(
            &player_uuid,
            &previous,
            &wire,
            administrator,
        )?;
        {
            let mut sessions = self.inner.sessions.lock()
                .map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            service.live_inventories().set(&player_uuid, wire.clone());
            session.player_inventory_wire = Some(wire);
            apply_inventory_report(session, &report);
        }
        self.sync_active_items(id, player_entity_id, &report);
        Ok(Some(report))
    }

    /// Load the persisted Player revive warps (UniverseServer::doDisconnection).
    pub fn load_revive_store(&self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let warps = if path.exists() {
            let bytes = fs::read(&path).with_context(|| format!("read revive warp store {}", path.display()))?;
            serde_json::from_slice(&bytes).with_context(|| format!("parse revive warp store {}", path.display()))?
        } else {
            BTreeMap::new()
        };
        *self.inner.revive_warps.lock().map_err(|_| anyhow::anyhow!("revive warp registry poisoned"))? = warps;
        *self.inner.revive_store_path.lock().map_err(|_| anyhow::anyhow!("revive store path lock poisoned"))? = Some(path);
        Ok(())
    }

    /// `doDisconnection`: reviveWarp = WarpToWorld(currentWorld,
    /// SpawnTargetPosition(playerRevivePosition)), where playerRevivePosition is
    /// `player->position() + feetOffset()`. `revive` is that
    /// World and position; none leaves the stored warp as it is.
    pub fn record_revive_warp(&self, id: ConnectionId, revive: Option<(String, [f32; 2])>) -> Result<()> {
        let Some((world, position)) = revive else { return Ok(()); };
        let uuid = {
            let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let Some(session) = sessions.get(&id) else { return Ok(()); };
            let Some(uuid) = session.player_uuid.clone() else { return Ok(()); };
            uuid
        };
        self.inner.revive_warps.lock().map_err(|_| anyhow::anyhow!("revive warp registry poisoned"))?
            .insert(uuid.to_ascii_lowercase(), (world, position));
        let Some(path) = self.inner.revive_store_path.lock().map_err(|_| anyhow::anyhow!("revive store path lock poisoned"))?.clone() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let bytes = serde_json::to_vec_pretty(&*self.inner.revive_warps.lock().map_err(|_| anyhow::anyhow!("revive warp registry poisoned"))?)?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, bytes).with_context(|| format!("write {}", temporary.display()))?;
        fs::rename(&temporary, &path).with_context(|| format!("replace {}", path.display()))?;
        Ok(())
    }

    /// Login: the stored reviveWarp (UniverseServer::clientWarpPlayer). The
    /// position becomes the next WorldStart playerStart for that World.
    pub fn take_revive_warp(&self, id: ConnectionId, player_uuid: &str) -> Option<String> {
        let (world, position) = self.inner.revive_warps.lock().ok()?.get(&player_uuid.to_ascii_lowercase()).cloned()?;
        self.inner.pending_player_starts.lock().ok()?.insert(id, (world.clone(), position));
        Some(world)
    }

    /// Current World and playerRevivePosition (`position + feetOffset`).
    pub fn player_world_position(&self, id: ConnectionId, feet_offset: [f32; 2]) -> Option<(String, [f32; 2])> {
        let sessions = self.inner.sessions.lock().ok()?;
        let session = sessions.get(&id)?;
        let world = session.world.clone()?;
        let state = &session.world_client_state;
        if !state.initialized || state.window.is_empty() { return None; }
        let center = state.window.center();
        Some((world, [center.x + feet_offset[0], center.y + feet_offset[1]]))
    }

    pub fn set_return_warp(&self, id: ConnectionId, world: String, position: [f32; 2]) {
        if let Ok(mut warps) = self.inner.return_warps.lock() { warps.insert(id, (world, position)); }
    }

    pub fn return_warp(&self, id: ConnectionId) -> Option<(String, [f32; 2])> {
        self.inner.return_warps.lock().ok()?.get(&id).cloned()
    }

    /// SpawnTarget position for the next WorldStart of `world`.
    pub fn set_player_start(&self, id: ConnectionId, world: &str, position: [f32; 2]) {
        if let Ok(mut pending) = self.inner.pending_player_starts.lock() { pending.insert(id, (world.to_owned(), position)); }
    }

    /// `team.*` client-context RPC (TeamManager), with the connected player
    /// list refreshed first (UniverseServer::updateTeams).
    pub fn team_rpc(&self, handler: &str, arguments: &JsonValue) -> Option<JsonValue> {
        if !handler.starts_with("team.") { return None; }
        let mut connected: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Ok(sessions) = self.inner.sessions.lock() {
            for session in sessions.values() {
                if let (Some(name), Some(uuid)) = (session.player_name.as_deref(), session.player_uuid.as_deref()) {
                    connected.entry(name.to_lowercase()).or_default().push(uuid.to_ascii_lowercase());
                }
            }
        }
        let mut teams = self.inner.teams.lock().ok()?;
        teams.set_connected_players(connected);
        teams.handle(handler, arguments)
    }

    /// TeamManager::getPvpTeam (0 = not in a team: solo PvP team).
    pub fn pvp_team(&self, player_uuid: &str) -> u16 {
        self.inner.teams.lock().map(|t| t.pvp_team(&player_uuid.to_ascii_lowercase())).unwrap_or(0)
    }

    /// UniverseServer::getClientForUuid.
    pub fn connection_for_uuid(&self, uuid_hex: &str) -> Option<ConnectionId> {
        let sessions = self.inner.sessions.lock().ok()?;
        sessions.iter().find(|(_, s)| s.player_uuid.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(uuid_hex))).map(|(id, _)| *id)
    }

    /// Consume the pending SpawnTargetPosition when entering `world`.
    pub fn take_player_start(&self, id: ConnectionId, world: &str) -> Option<[f32; 2]> {
        let mut pending = self.inner.pending_player_starts.lock().ok()?;
        let (target, position) = pending.remove(&id)?;
        (target == world).then_some(position)
    }

    /// Load the persistent UUID -> command permission grant database.
    /// Administrators always receive an implicit wildcard and are not written
    /// into this file.
    pub fn load_permission_store(&self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let grants = if path.exists() {
            let bytes = fs::read(&path)
                .with_context(|| format!("read command permission store {}", path.display()))?;
            let raw: BTreeMap<String, BTreeSet<String>> = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse command permission store {}", path.display()))?;
            raw.into_iter()
                .map(|(uuid, values)| {
                    let uuid = uuid.trim().to_ascii_lowercase();
                    let values = values.into_iter().map(|value| normalize_permission(&value)).collect::<Result<BTreeSet<_>>>()?;
                    Ok((uuid, values))
                })
                .collect::<Result<BTreeMap<_, _>>>()?
        } else {
            BTreeMap::new()
        };
        *self.inner.permission_grants.lock().map_err(|_| anyhow::anyhow!("permission grant registry poisoned"))? = grants;
        *self.inner.permission_store_path.lock().map_err(|_| anyhow::anyhow!("permission store path lock poisoned"))? = Some(path);
        Ok(())
    }

    pub fn has_permission(&self, id: ConnectionId, permission: &str) -> Result<bool> {
        let permission = normalize_permission(permission)?;
        let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
        Ok(session.administrator || permission_matches(&session.permissions, &permission))
    }

    pub fn permissions(&self, id: ConnectionId) -> Result<Vec<String>> {
        let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
        let mut values = session.permissions.iter().cloned().collect::<Vec<_>>();
        if session.administrator { values.insert(0, "*".to_owned()); }
        Ok(values)
    }

    pub fn grant_permission(&self, id: ConnectionId, permission: &str) -> Result<Vec<String>> {
        let permission = normalize_permission(permission)?;
        let uuid = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            session.permissions.insert(permission.clone());
            session.player_uuid.clone().context("cannot persist permission before ClientConnect identity")?
        };
        self.inner.permission_grants.lock().map_err(|_| anyhow::anyhow!("permission grant registry poisoned"))?
            .entry(uuid.to_ascii_lowercase()).or_default().insert(permission);
        self.persist_permission_store()?;
        self.permissions(id)
    }

    pub fn revoke_permission(&self, id: ConnectionId, permission: &str) -> Result<Vec<String>> {
        let permission = normalize_permission(permission)?;
        let uuid = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            session.permissions.remove(&permission);
            session.player_uuid.clone().context("cannot persist permission before ClientConnect identity")?
        };
        {
            let mut grants = self
                .inner
                .permission_grants
                .lock()
                .map_err(|_| anyhow::anyhow!("permission grant registry poisoned"))?;
            let key = uuid.to_ascii_lowercase();
            let remove_key = if let Some(values) = grants.get_mut(&key) {
                values.remove(&permission);
                values.is_empty()
            } else {
                false
            };
            if remove_key {
                grants.remove(&key);
            }
        }
        self.persist_permission_store()?;
        self.permissions(id)
    }

    fn persist_permission_store(&self) -> Result<()> {
        let Some(path) = self.inner.permission_store_path.lock().map_err(|_| anyhow::anyhow!("permission store path lock poisoned"))?.clone() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let bytes = serde_json::to_vec_pretty(
            &*self
                .inner
                .permission_grants
                .lock()
                .map_err(|_| anyhow::anyhow!("permission grant registry poisoned"))?,
        )?;
        let temporary = path.with_extension("tmp");
        let backup = path.with_extension("bak");
        {
            use std::io::Write as _;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&temporary)
                .with_context(|| format!("open temporary permission store {}", temporary.display()))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        let _ = fs::remove_file(&backup);
        if path.exists() {
            fs::rename(&path, &backup)
                .with_context(|| format!("rotate permission store {}", path.display()))?;
        }
        if let Err(error) = fs::rename(&temporary, &path) {
            if backup.exists() && !path.exists() {
                let _ = fs::rename(&backup, &path);
            }
            return Err(error).with_context(|| format!("publish permission store {}", path.display()));
        }
        let _ = fs::remove_file(&backup);
        Ok(())
    }

    /// The client was admitted (Vanilla `m_clients.add(nextId(), ...)`):
    /// the next connection starts looking after its id.
    pub fn commit_connection_id(&self, id: ConnectionId) {
        let next = if id >= MAX_CLIENT_CONNECTION_ID { 1 } else { id + 1 };
        self.inner.next_connection_id.store(next, Ordering::Relaxed);
    }

    pub fn allocate(&self, remote: ClientAddress) -> Result<ConnectionId> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        if sessions.len() >= self.maximum_connections {
            bail!("maximum Flux connections reached");
        }
        // Vanilla `m_clients.nextId()` (IdMap 1..=MaxClientConnectionId):
        // the first free id from the cursor, which only moves when a client
        // is admitted (`commit_connection_id`). Connections that never get
        // that far (port probes, failed handshakes) do not use an id up.
        let cycle = |id: u64| if id == 0 || id > MAX_CLIENT_CONNECTION_ID { 1 } else { id };
        let mut id = cycle(self.inner.next_connection_id.load(Ordering::Relaxed));
        let mut tried = 0;
        while sessions.contains_key(&id) {
            id = cycle(id + 1);
            tried += 1;
            if tried > MAX_CLIENT_CONNECTION_ID {
                bail!("Starbound connection id space exhausted");
            }
        }
        sessions.insert(id, SessionState {
            remote,
            player_name: None,
            player_uuid: None,
            species: None,
            account: None,
            handshake_state: HandshakeState::AwaitProtocolRequest,
            world: None,
            acknowledged: false,
            unanswered_finds: Vec::new(),
            administrator: false,
            can_become_admin: false,
            admin_flag:Arc::new(AtomicBool::new(false)), lifetime_flag:Arc::new(AtomicBool::new(true)),
            ghost: false,
            pvp: false,
            team: crate::combat::EntityDamageTeam::new(crate::combat::TeamType::Friendly, 0),
            spectator: SpectatorMode::default(),
            permissions: BTreeSet::new(),
            world_client_state: WorldClientState::default(),
            streamed_sectors: BTreeSet::new(),
            sector_transmissions: 0,
            capability_notices: BTreeMap::new(),
            ship_chunks: Arc::new(Default::default()),
            ship_sync: ShipSync::Pending,
            ship_upgrades: None,
            ship_coordinate: CelestialCoord::default(),
            ship_location: SystemLocation::None,
            orbit_warp: None,
            ship_warp: None,
            intro_complete: false,
            player_inventory_wire: None,
            semantic_player_entity_id: 0,
            inventory_revision: 0,
            primary_held_item: None,
            secondary_held_item: None,
        });
        Ok(id)
    }

    pub fn register_writer(&self, id: ConnectionId, writer: Sender<SessionCommand>) -> Result<()> {
        if !self.contains(id) {
            bail!("cannot register writer for unknown connection {id}");
        }
        self.inner.writers.lock().map_err(|_| anyhow::anyhow!("session writer registry poisoned"))?.insert(id, writer);
        Ok(())
    }

    pub fn register_identity(
        &self,
        id: ConnectionId,
        player_name: String,
        player_uuid: String,
        species: String,
        account: String,
    ) -> Result<()> {
        {
            let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            if !sessions.contains_key(&id) { bail!("unknown connection {id}"); }
            if sessions.iter().any(|(&other_id, state)| {
                other_id != id && state.player_uuid.as_deref() == Some(player_uuid.as_str())
            }) {
                bail!("Duplicate player UUID");
            }
        }
        let inventory_service = self.inner.inventory_service.lock()
            .map_err(|_| anyhow::anyhow!("inventory service lock poisoned"))?.clone();
        if let Some(service) = inventory_service {
            service.bind_player_name(&player_uuid,&player_name)?;
            service.load_or_create_for_species(&player_uuid, &species)
                .with_context(|| format!("load authoritative inventory for Player {player_uuid}"))?;
        }
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        if sessions.iter().any(|(&other_id, state)| {
            other_id != id && state.player_uuid.as_deref() == Some(player_uuid.as_str())
        }) {
            bail!("Duplicate player UUID");
        }
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.player_name = Some(player_name);
        session.player_uuid = Some(player_uuid.clone());
        session.permissions = self.inner.permission_grants
            .lock()
            .map_err(|_| anyhow::anyhow!("permission grant registry poisoned"))?
            .get(&player_uuid.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default();
        session.species = Some(species);
        session.account = (!account.is_empty()).then_some(account);
        Ok(())
    }


    pub fn register_ship_state(
        &self,
        id: ConnectionId,
        ship_chunks: Vec<ShipChunk>,
        ship_upgrades: ShipUpgrades,
        intro_complete: bool,
    ) -> Result<()> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.ship_chunks = Arc::new(ship_chunks.into_iter().filter_map(|c| Some((c.key, c.value?))).collect());
        session.ship_sync = ShipSync::Pending;
        session.ship_upgrades = Some(ship_upgrades);
        session.intro_complete = intro_complete;
        Ok(())
    }

    /// The client's ship chunks for `shipWorldPromise`, once per
    /// connection; from then on the ship is kept in step with the client.
    pub fn begin_ship_adoption(&self, id: ConnectionId) -> Option<Arc<crate::world::vanilla_storage::WorldChunks>> {
        let mut sessions = self.inner.sessions.lock().ok()?;
        let session = sessions.get_mut(&id)?;
        if session.ship_sync != ShipSync::Pending { return None; }
        session.ship_sync = ShipSync::Active;
        Some(session.ship_chunks.clone())
    }

    /// The client's ship could not be read: never overwrite its ship file.
    pub fn disable_ship_sync(&self, id: ConnectionId) {
        if let Some(session) = self.inner.sessions.lock().ok().as_mut().and_then(|s| s.get_mut(&id)) { session.ship_sync = ShipSync::Disabled; }
    }

    pub fn ship_sync_active(&self, id: ConnectionId) -> bool {
        self.inner.sessions.lock().ok().and_then(|s| s.get(&id).map(|s| s.ship_sync == ShipSync::Active)).unwrap_or(false)
    }

    /// `ServerClientContext::updateShipChunks`: the serialized update that
    /// turns the client's chunks into `chunks` (empty when equal).
    pub fn ship_chunks_update(&self, id: ConnectionId, chunks: crate::world::vanilla_storage::WorldChunks) -> Result<Vec<u8>> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        let update = crate::world::vanilla_storage::chunks_update(&session.ship_chunks, &chunks);
        session.ship_chunks = Arc::new(chunks);
        Ok(if update.is_empty() { Vec::new() } else { crate::world::vanilla_storage::encode_chunks_update(&update) })
    }

    /// A ClientContextUpdate carrying a ship chunks update.
    pub fn send_client_context_ship(&self, id: ConnectionId, ship_chunks: &[u8]) -> Result<()> {
        let (team, upgrades, navigation) = {
            let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
            (session.team, session.ship_upgrades.clone(), navigation_of(session))
        };
        self.send_packet(id, crate::network::rust_world::client_context_update_ship(None, Some(team), upgrades.as_ref(), Some(&navigation), &[], ship_chunks))
    }

    pub fn ship_upgrades(&self, id: ConnectionId) -> Option<ShipUpgrades> {
        self.inner.sessions.lock().ok()?.get(&id)?.ship_upgrades.clone()
    }

    /// ServerClientContext::setShipUpgrades.
    pub fn set_ship_upgrades(&self, id: ConnectionId, upgrades: ShipUpgrades) -> Result<()> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?.ship_upgrades = Some(upgrades);
        Ok(())
    }

    pub fn set_handshake_state(&self, id: ConnectionId, state: HandshakeState) {
        if let Ok(mut sessions) = self.inner.sessions.lock() {
            if let Some(session) = sessions.get_mut(&id) {
                session.handshake_state = state;
            }
        }
    }

    pub fn connection_lifetime(&self,id:ConnectionId)->Option<Arc<AtomicBool>> {
        self.inner.sessions.lock().ok()?.get(&id).map(|s|s.lifetime_flag.clone())
    }
    pub fn retire_player_entity(&self, id: ConnectionId, entity_id: i32) -> Result<()> {
        let mut sessions=self.inner.sessions.lock().map_err(|_|anyhow::anyhow!("session registry poisoned"))?;
        let session=sessions.get_mut(&id).context("unknown Player session")?;
        if session.semantic_player_entity_id == entity_id {
            session.semantic_player_entity_id=0;
            session.player_inventory_wire=None;
            if session.world_client_state.player_entity_id == entity_id {session.world_client_state.player_entity_id=0;}
        }
        Ok(())
    }
    pub fn enter_world(&self, id: ConnectionId, world: String) -> Result<()> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        // warpPlayers: orbitWarpAction is cleared, and set from the owner's
        // SystemWorld ship when the destination is a ClientShipWorld.
        let owner = world.strip_prefix("ClientShipWorld:").map(str::to_ascii_lowercase);
        session.world = Some(world);
        session.orbit_warp = None;
        if let Some(owner) = owner {
            let orbit = sessions.values().find(|other| other.player_uuid.as_deref().map(str::to_ascii_lowercase).as_deref() == Some(owner.as_str()))
                .and_then(|other| other.ship_warp.clone());
            if let Some(session) = sessions.get_mut(&id) { session.orbit_warp = orbit; }
        }
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.acknowledged = false;
        session.world_client_state = WorldClientState::default();
        session.streamed_sectors.clear();
        session.sector_transmissions = 0;
        Ok(())
    }

    pub fn acknowledge_world(&self, id: ConnectionId) -> Result<String> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        let world = session.world.clone().context("connection has no active Rust World")?;
        session.acknowledged = true;
        Ok(world)
    }

    /// A FindUniqueEntity that belongs to no World any more. The Vanilla
    /// client asks for an id once and never again while it waits, so the
    /// request is answered when the next World is up.
    pub fn defer_unanswered_find(&self, id: ConnectionId, unique_id: String) {
        const MAX_DEFERRED: usize = 256;
        let Ok(mut sessions) = self.inner.sessions.lock() else { return; };
        if let Some(session) = sessions.get_mut(&id) {
            if session.unanswered_finds.len() < MAX_DEFERRED { session.unanswered_finds.push(unique_id); }
        }
    }

    pub fn take_unanswered_finds(&self, id: ConnectionId) -> Vec<String> {
        self.inner.sessions.lock().ok()
            .and_then(|mut sessions| sessions.get_mut(&id).map(|session| std::mem::take(&mut session.unanswered_finds)))
            .unwrap_or_default()
    }

    pub fn leave_world(&self, id: ConnectionId) -> Option<String> {
        let (world, player_uuid) = {
            let mut sessions = self.inner.sessions.lock().ok()?;
            let session = sessions.get_mut(&id)?;
            session.acknowledged = false;
            session.world_client_state = WorldClientState::default();
            session.streamed_sectors.clear();
            session.sector_transmissions = 0;
            session.player_inventory_wire = None;
            session.semantic_player_entity_id = 0;
            session.primary_held_item = None;
            session.secondary_held_item = None;
            (session.world.take(), session.player_uuid.clone())
        };
        if let Some(player_uuid) = player_uuid.as_deref() {
            self.shutdown_active_items(id, player_uuid);
        }
        world
    }

    pub fn apply_world_client_state_delta(&self, id: ConnectionId, delta: &[u8]) -> Result<WorldClientState> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.world_client_state.apply_delta(delta)?;
        Ok(session.world_client_state.clone())
    }

    pub fn sector_subscription_delta(
        &self,
        id: ConnectionId,
        next: &BTreeSet<SectorPos>,
    ) -> Result<SectorSubscriptionDelta> {
        let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
        Ok(SectorSubscriptionDelta {
            entered: next.difference(&session.streamed_sectors).copied().collect(),
            left: session.streamed_sectors.difference(next).copied().collect(),
            active: next.len(),
        })
    }

    pub fn commit_sector_subscription(
        &self,
        id: ConnectionId,
        next: BTreeSet<SectorPos>,
        transmitted: usize,
    ) -> Result<()> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.streamed_sectors = next;
        session.sector_transmissions = session
            .sector_transmissions
            .saturating_add(u64::try_from(transmitted).unwrap_or(u64::MAX));
        Ok(())
    }

    pub fn initialize_sector_subscription<I>(&self, id: ConnectionId, positions: I) -> Result<usize>
    where
        I: IntoIterator<Item = SectorPos>,
    {
        let positions = positions.into_iter().collect::<BTreeSet<_>>();
        let count = positions.len();
        self.commit_sector_subscription(id, positions, count)?;
        Ok(count)
    }

    pub fn should_emit_capability_notice(&self, id: ConnectionId, capability: &str, interval: Duration) -> Result<bool> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        let now = Instant::now();
        if session.capability_notices.get(capability).is_some_and(|last| now.duration_since(*last) < interval) {
            return Ok(false);
        }
        session.capability_notices.insert(capability.to_owned(), now);
        Ok(true)
    }

    pub fn register_entity_message_route(
        &self,
        request_id: [u8; 16],
        requester: ConnectionId,
        responder: ConnectionId,
    ) -> Result<()> {
        let mut routes = self.inner.entity_message_routes.lock()
            .map_err(|_| anyhow::anyhow!("entity message route registry poisoned"))?;
        if routes.len() >= 65_536 {
            bail!("entity message route registry reached its safety limit");
        }
        if routes.insert(request_id, (requester, responder)).is_some() {
            bail!("duplicate EntityMessage request UUID");
        }
        Ok(())
    }

    pub fn take_entity_message_route(
        &self,
        request_id: &[u8; 16],
        responder: ConnectionId,
    ) -> Result<Option<ConnectionId>> {
        let mut routes = self
            .inner
            .entity_message_routes
            .lock()
            .map_err(|_| anyhow::anyhow!("entity message route registry poisoned"))?;
        let Some((requester, expected_responder)) = routes.get(request_id).copied() else {
            return Ok(None);
        };
        if expected_responder != responder {
            bail!(
                "EntityMessageResponse arrived from connection {responder}, expected {expected_responder}"
            );
        }
        routes.remove(request_id);
        Ok(Some(requester))
    }

    fn sync_active_items(
        &self,
        id: ConnectionId,
        player_entity_id: i32,
        report: &PlayerInventoryReconcileReport,
    ) {
        let registry = match self.inner.active_item_registry.lock() {
            Ok(registry) => registry.clone(),
            Err(_) => {
                tracing::error!(connection_id = id, "ActiveItem registry lock poisoned");
                return;
            }
        };
        let Some(registry) = registry else { return; };
        let player_uuid = match self.player_uuid(id) {
            Ok(uuid) => uuid,
            Err(error) => {
                tracing::warn!(connection_id = id, error = %format!("{error:#}"), "cannot synchronize ActiveItems without Player UUID");
                return;
            }
        };

        let mut retained = Vec::new();
        let mut remove_empty = false;
        match self.inner.active_items.lock() {
            Ok(mut active_items) => {
                let hands = active_items.entry(id).or_default();
                if let Some(storage) = replace_active_hand(
                    &mut hands.primary,
                    report.primary_held_slot.clone(),
                    report.primary_held_item.clone(),
                    registry.as_ref(),
                    player_entity_id,
                    ActiveItemHand::Primary,
                ) { retained.push(storage); }
                if let Some(storage) = replace_active_hand(
                    &mut hands.secondary,
                    report.secondary_held_slot.clone(),
                    report.secondary_held_item.clone(),
                    registry.as_ref(),
                    player_entity_id,
                    ActiveItemHand::Secondary,
                ) { retained.push(storage); }
                remove_empty = hands.primary.is_none() && hands.secondary.is_none();
                if remove_empty { active_items.remove(&id); }
            }
            Err(_) => tracing::error!(connection_id = id, "ActiveItem runtime registry lock poisoned"),
        }
        for storage in retained {
            self.persist_retained_active_item(id, &player_uuid, storage);
        }
        if remove_empty {
            tracing::trace!(connection_id = id, "Player has no script-backed ActiveItems equipped");
        }
    }

    pub fn tick_active_items(&self, id: ConnectionId) {
        let player_uuid = match self.player_uuid(id) {
            Ok(uuid) => uuid,
            Err(_) => return,
        };
        let mut retained = Vec::new();
        let mut active_items = match self.inner.active_items.lock() {
            Ok(active_items) => active_items,
            Err(_) => {
                tracing::error!(connection_id = id, "ActiveItem runtime registry lock poisoned");
                return;
            }
        };
        let Some(hands) = active_items.get_mut(&id) else { return; };
        hands.checkpoint_ticks = hands.checkpoint_ticks.saturating_add(1);
        for hand in [&mut hands.primary, &mut hands.secondary].into_iter().flatten() {
            if let Err(error) = hand.runtime.tick() {
                tracing::warn!(
                    connection_id = id,
                    item = hand.runtime.descriptor().name(),
                    hand = hand.runtime.hand().name(),
                    error = %format!("{error:#}"),
                    "ActiveItem script disabled after update failure"
                );
            }
        }
        if hands.checkpoint_ticks >= 300 {
            hands.checkpoint_ticks = 0;
            for hand in [&mut hands.primary, &mut hands.secondary].into_iter().flatten() {
                let Some(slot) = hand.slot.clone() else { continue; };
                match hand.runtime.take_retained_storage_if_changed() {
                    Ok(Some(storage)) => retained.push(RetainedActiveItemStorage {
                        slot,
                        expected: hand.runtime.descriptor().clone(),
                        storage,
                    }),
                    Ok(None) => {},
                    Err(error) => tracing::warn!(
                        connection_id = id,
                        item = hand.runtime.descriptor().name(),
                        error = %format!("{error:#}"),
                        "failed to checkpoint retained ActiveItem storage"
                    ),
                }
            }
        }
        drop(active_items);
        for storage in retained {
            self.persist_retained_active_item(id, &player_uuid, storage);
        }
    }

    fn shutdown_active_items(&self, id: ConnectionId, player_uuid: &str) {
        let hands = match self.inner.active_items.lock() {
            Ok(mut active_items) => active_items.remove(&id),
            Err(_) => {
                tracing::error!(connection_id = id, "ActiveItem runtime registry lock poisoned during shutdown");
                None
            }
        };
        let Some(mut hands) = hands else { return; };
        for hand in [&mut hands.primary, &mut hands.secondary].into_iter().flatten() {
            let Some(slot) = hand.slot.clone() else { continue; };
            match hand.runtime.shutdown() {
                Ok(Some(storage)) => self.persist_retained_active_item(id, player_uuid, RetainedActiveItemStorage {
                    slot,
                    expected: hand.runtime.descriptor().clone(),
                    storage,
                }),
                Ok(None) => {},
                Err(error) => tracing::warn!(
                    connection_id = id,
                    item = hand.runtime.descriptor().name(),
                    error = %format!("{error:#}"),
                    "failed to shut down ActiveItem script cleanly"
                ),
            }
        }
    }

    fn persist_retained_active_item(
        &self,
        id: ConnectionId,
        player_uuid: &str,
        retained: RetainedActiveItemStorage,
    ) {
        let service = match self.inner.inventory_service.lock() {
            Ok(service) => service.clone(),
            Err(_) => {
                tracing::error!(connection_id = id, "inventory service lock poisoned while retaining ActiveItem storage");
                return;
            }
        };
        let Some(service) = service else { return; };
        match service.retain_active_item_storage(
            player_uuid,
            &retained.slot,
            &retained.expected,
            retained.storage,
        ) {
            Ok(Some(replacement)) => {
                if let Ok(mut sessions) = self.inner.sessions.lock() {
                    if let Some(session) = sessions.get_mut(&id) {
                        if let Some(wire) = session.player_inventory_wire.as_mut() {
                            if let Err(error) = wire.replace_descriptor(&retained.slot, replacement) {
                                tracing::warn!(connection_id = id, error = %format!("{error:#}"), "failed to update semantic Player wire state after ActiveItem storage checkpoint");
                            }
                        }
                        if let Ok(snapshot) = service.snapshot(player_uuid) {
                            session.inventory_revision = snapshot.revision;
                        }
                    }
                }
            }
            Ok(None) => tracing::debug!(
                connection_id = id,
                item = retained.expected.name(),
                "skipped retained ActiveItem storage because the authoritative slot changed"
            ),
            Err(error) => tracing::warn!(
                connection_id = id,
                item = retained.expected.name(),
                error = %format!("{error:#}"),
                "failed to persist retained ActiveItem storage"
            ),
        }
    }

    pub fn remove(&self, id: ConnectionId) -> Option<SessionSnapshot> {
        if let Ok(mut writers) = self.inner.writers.lock() {
            writers.remove(&id);
        }
        let state = self.inner.sessions.lock().ok()?.remove(&id)?;
        state.admin_flag.store(false,Ordering::Release);
        state.lifetime_flag.store(false,Ordering::Release);
        if let Ok(mut routes) = self.inner.entity_message_routes.lock() {
            routes.retain(|_, (requester, responder)| *requester != id && *responder != id);
        }
        if let Ok(mut warps) = self.inner.return_warps.lock() { warps.remove(&id); }
        if let Some(uuid) = state.player_uuid.as_deref() {
            if let Ok(mut teams) = self.inner.teams.lock() { teams.player_disconnected(&uuid.to_ascii_lowercase()); }
            self.shutdown_active_items(id, uuid);
            let service = self.inner.inventory_service.lock().ok().and_then(|service| service.clone());
            if let Some(service) = service {
                if let Err(error) = service.unload(uuid) {
                    tracing::error!(player_uuid = uuid, error = %format!("{error:#}"), "failed to flush authoritative Player inventory on disconnect");
                }
            }
        }
        Some(snapshot(id, state))
    }


    pub fn contains(&self, id: ConnectionId) -> bool {
        self.inner.sessions.lock().map(|sessions| sessions.contains_key(&id)).unwrap_or(false)
    }

    pub fn active_count(&self) -> usize {
        self.inner.sessions.lock().map(|sessions| sessions.len()).unwrap_or(0)
    }

    pub fn snapshots(&self) -> Vec<SessionSnapshot> {
        self.inner.sessions.lock().map(|sessions| {
            sessions.iter().map(|(&id, state)| snapshot(id, state.clone())).collect()
        }).unwrap_or_default()
    }

    pub fn snapshot(&self, id: ConnectionId) -> Option<SessionSnapshot> {
        self.inner.sessions.lock().ok()?.get(&id).cloned().map(|state| snapshot(id, state))
    }

    pub fn find_player(&self, name: &str) -> Option<SessionSnapshot> {
        let name = name.trim();
        self.snapshots().into_iter().find(|session| {
            session.player_name.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(name))
        })
    }

    pub fn send(&self, id: ConnectionId, command: SessionCommand) -> Result<()> {
        let writers = self.inner.writers.lock().map_err(|_| anyhow::anyhow!("session writer registry poisoned"))?;
        let writer = writers.get(&id).with_context(|| format!("connection {id} has no writer"))?;
        writer.try_send(command).map_err(|error| anyhow::anyhow!("connection {id} writer queue rejected command: {error}"))
    }

    pub fn send_packet(&self, id: ConnectionId, packet: PacketGroup) -> Result<()> {
        self.send_shared_packet(id, Arc::new(packet))
    }

    pub fn send_world_packet(&self, id: ConnectionId, world: &str, packet: PacketGroup) -> Result<()> {
        self.send(id, SessionCommand::WorldPacket(world.to_owned(), Arc::new(packet)))
    }

    pub fn send_shared_packet(&self, id: ConnectionId, packet: Arc<PacketGroup>) -> Result<()> {
        self.send(id, SessionCommand::Packet(packet))
    }

    /// ChatProcessor::handleCommand: a command's reply goes to the issuer as
    /// MessageContext::CommandResult from ServerConnectionId, nick "server".
    pub fn command_result(&self, id: ConnectionId, message: &str) -> Result<()> {
        self.send_packet(id, chat_receive(4, "", 0, "server", message))
    }

    pub fn whisper(&self, id: ConnectionId, message: &str) -> Result<()> {
        self.send_packet(id, chat_receive(3, "", 0, "Flux", message))
    }

    /// UniverseServer::processChat for a plain chat line (ChatSendMode
    /// Broadcast 0, Local 1, Party 2): Broadcast to everyone, Party to the
    /// sender's team channel (Local without a team), Local to the clients
    /// on the sender's World. The message carries the sender's connection
    /// (clients put its chat bubble over that Player) and nick.
    pub fn chat(&self, from: ConnectionId, send_mode: u8, text: &str) -> Result<()> {
        let snapshots = self.snapshots();
        let Some(sender) = snapshots.iter().find(|session| session.connection_id == from) else { return Ok(()); };
        let nick = sender.player_name.clone().unwrap_or_default();
        tracing::info!("Chat: <{nick}> {text}");
        let uuid = sender.player_uuid.as_deref().map(str::to_ascii_lowercase);
        let team = uuid.as_deref().and_then(|uuid| self.inner.teams.lock().ok().and_then(|teams| teams.team_of(uuid)));
        // MessageContext::Mode: Local 0, Party 1, Broadcast 2.
        let (mode, channel, recipients): (u8, String, Vec<ConnectionId>) = match (send_mode, team) {
            (0, _) => (2, String::new(), snapshots.iter().map(|session| session.connection_id).collect()),
            (2, Some(team)) => {
                let teams = self.inner.teams.lock().map_err(|_| anyhow::anyhow!("team manager lock poisoned"))?;
                let members = snapshots.iter()
                    .filter(|session| session.player_uuid.as_deref()
                        .is_some_and(|uuid| teams.team_of(&uuid.to_ascii_lowercase()).as_deref() == Some(team.as_str())))
                    .map(|session| session.connection_id).collect();
                (1, team, members)
            }
            _ => {
                let world = sender.world.clone().unwrap_or_default();
                let members = snapshots.iter()
                    .filter(|session| !world.is_empty() && session.world.as_deref() == Some(world.as_str()))
                    .map(|session| session.connection_id).collect();
                (0, world, members)
            }
        };
        let from_connection = u16::try_from(from).unwrap_or(0);
        let packet = Arc::new(chat_receive(mode, &channel, from_connection, &nick, text));
        let mut first_error = None;
        for id in recipients {
            if let Err(error) = self.send_shared_packet(id, packet.clone()) {
                if first_error.is_none() { first_error = Some(error); }
            }
        }
        if let Some(error) = first_error { return Err(error); }
        Ok(())
    }

    /// ChatProcessor::connectClient / disconnectClient: "Player '<nick>'
    /// connected|disconnected", a Broadcast from "server" to every other
    /// Player in chat.
    pub fn announce_presence(&self, id: ConnectionId, nick: &str, connected: bool) {
        let text = format!("Player '{nick}' {}", if connected { "connected" } else { "disconnected" });
        let packet = Arc::new(chat_receive(2, "", 0, "server", &text));
        for session in self.snapshots() {
            if session.connection_id != id && session.player_uuid.is_some() {
                let _ = self.send_shared_packet(session.connection_id, packet.clone());
            }
        }
    }

    pub fn broadcast(&self, sender: &str, message: &str) -> Result<()> {
        let rendered_sender = if sender.trim().is_empty() { "Flux" } else { sender.trim() };
        let packet = Arc::new(chat_receive(2, "", 0, rendered_sender, message));
        let ids = self.snapshots().into_iter().map(|session| session.connection_id).collect::<Vec<_>>();
        let mut first_error = None;
        for id in ids {
            if let Err(error) = self.send_shared_packet(id, packet.clone()) {
                if first_error.is_none() { first_error = Some(error); }
            }
        }
        if let Some(error) = first_error { return Err(error); }
        Ok(())
    }

    pub fn request_world(&self, id: ConnectionId, world: &str) -> Result<()> {
        self.send(id, SessionCommand::EnterWorld(world.to_owned()))
    }

    pub fn disconnect(&self, id: ConnectionId, reason: &str) -> Result<()> {
        let writers=self.inner.writers.lock().map_err(|_|anyhow::anyhow!("session writer registry poisoned"))?;
        let writer=writers.get(&id).context("unknown connection writer")?;
        if writer.try_send(SessionCommand::Disconnect(reason.to_owned())).is_err() {writer.close();}
        Ok(())
    }

    pub fn admin_flag(&self,id:ConnectionId)->Option<Arc<AtomicBool>> {
        self.inner.sessions.lock().ok()?.get(&id).map(|s|s.admin_flag.clone())
    }
    pub fn is_administrator(&self,id:ConnectionId)->bool {
        self.inner.sessions.lock().ok().and_then(|values|values.get(&id).map(|s|s.administrator)).unwrap_or(false)
    }
    /// ServerClientContext::setAdmin. The state is persisted per Player UUID
    /// like Vanilla's `<uuid>.clientcontext` `isAdmin`.
    pub fn set_admin(&self, id: ConnectionId, administrator: bool) -> Result<()> {
        let uuid = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            session.administrator = administrator;
            session.admin_flag.store(administrator,Ordering::Release);
            session.player_uuid.clone()
        };
        if let Some(uuid) = uuid { self.store_admin_state(&uuid, administrator)?; }
        Ok(())
    }

    /// Load the persisted per-Player ship coordinates / locations.
    pub fn load_ship_location_store(&self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let states = if path.exists() {
            let bytes = fs::read(&path).with_context(|| format!("read ship location store {}", path.display()))?;
            serde_json::from_slice(&bytes).with_context(|| format!("parse ship location store {}", path.display()))?
        } else {
            BTreeMap::new()
        };
        *self.inner.ship_store.lock().map_err(|_| anyhow::anyhow!("ship store poisoned"))? = (states, Some(path));
        Ok(())
    }

    /// Login (the stored client context): the Player's shipCoordinate and
    /// systemLocation.
    pub fn restore_ship_location(&self, id: ConnectionId) -> Result<()> {
        let uuid = self.snapshot(id).and_then(|s| s.player_uuid).context("Player has no UUID yet")?;
        let stored = self.inner.ship_store.lock().map_err(|_| anyhow::anyhow!("ship store poisoned"))?
            .0.get(&uuid.to_ascii_lowercase()).cloned().unwrap_or(JsonValue::Null);
        let coordinate = stored.get("shipCoordinate").and_then(|v| CelestialCoord::from_json(v).ok()).unwrap_or_default();
        let location = stored.get("systemLocation").map_or(SystemLocation::None, SystemLocation::from_json);
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.ship_coordinate = coordinate;
        session.ship_location = location;
        Ok(())
    }

    /// `orbitWarpAction` of the ship this Player is on.
    pub fn orbit_warp(&self, id: ConnectionId) -> Option<OrbitWarp> {
        self.inner.sessions.lock().ok()?.get(&id)?.orbit_warp.clone()
    }

    /// The Player's ship coordinate and in-system location (orbit).
    pub fn ship_location(&self, id: ConnectionId) -> Option<(CelestialCoord, SystemLocation)> {
        let sessions = self.inner.sessions.lock().ok()?;
        let session = sessions.get(&id)?;
        Some((session.ship_coordinate, session.ship_location))
    }

    /// `setShipCoordinate` (+ `setShipLocation` when given) and the orbit
    /// warp action of every Player on this Player's ship (`flyShips` clears
    /// it, `arriveShips` sets clientWarpAction). Persisted per UUID.
    /// Returns the connections on the ship (their context changed).
    pub fn set_ship_location(&self, id: ConnectionId, coordinate: CelestialCoord, location: Option<SystemLocation>, warp: Option<OrbitWarp>) -> Result<Vec<ConnectionId>> {
        let (uuid, aboard, location) = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            session.ship_coordinate = coordinate;
            if let Some(location) = location { session.ship_location = location; }
            session.ship_warp = warp.clone();
            let location = session.ship_location;
            let uuid = session.player_uuid.clone().context("Player has no UUID yet")?.to_ascii_lowercase();
            let ship = format!("clientshipworld:{uuid}");
            let mut aboard = Vec::new();
            for (other_id, other) in sessions.iter_mut() {
                if other.world.as_deref().map(str::to_ascii_lowercase).as_deref() == Some(ship.as_str()) {
                    other.orbit_warp = warp.clone();
                    aboard.push(*other_id);
                }
            }
            (uuid, aboard, location)
        };
        let mut store = self.inner.ship_store.lock().map_err(|_| anyhow::anyhow!("ship store poisoned"))?;
        store.0.insert(uuid, json!({"shipCoordinate": coordinate.to_store(), "systemLocation": location.to_json()}));
        if let Some(path) = store.1.clone() {
            if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
            let temporary = path.with_extension("tmp");
            fs::write(&temporary, serde_json::to_vec_pretty(&store.0)?).with_context(|| format!("write {}", temporary.display()))?;
            fs::rename(&temporary, &path).with_context(|| format!("replace {}", path.display()))?;
        }
        Ok(aboard)
    }

    /// Load the persisted per-Player `isAdmin` states.
    pub fn load_admin_store(&self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let states = if path.exists() {
            let bytes = fs::read(&path).with_context(|| format!("read admin state store {}", path.display()))?;
            serde_json::from_slice(&bytes).with_context(|| format!("parse admin state store {}", path.display()))?
        } else {
            BTreeMap::new()
        };
        *self.inner.admin_store.lock().map_err(|_| anyhow::anyhow!("admin store poisoned"))? = (states, Some(path));
        Ok(())
    }

    fn store_admin_state(&self, uuid: &str, administrator: bool) -> Result<()> {
        let mut store = self.inner.admin_store.lock().map_err(|_| anyhow::anyhow!("admin store poisoned"))?;
        let key = uuid.to_ascii_lowercase();
        if store.0.get(&key).copied().unwrap_or(false) == administrator && store.0.contains_key(&key) { return Ok(()); }
        if administrator { store.0.insert(key, true); } else { store.0.remove(&key); }
        let Some(path) = store.1.clone() else { return Ok(()); };
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let bytes = serde_json::to_vec_pretty(&store.0)?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, bytes).with_context(|| format!("write {}", temporary.display()))?;
        fs::rename(&temporary, &path).with_context(|| format!("replace {}", path.display()))?;
        Ok(())
    }

    /// UniverseServer login: `canBecomeAdmin` comes from the account or the
    /// anonymous policy; the stored `isAdmin` is restored and reset to false
    /// when the Player is not eligible. Returns the resulting admin state.
    pub fn login_admin(&self, id: ConnectionId, can_become_admin: bool) -> Result<bool> {
        let uuid = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            session.can_become_admin = can_become_admin;
            session.player_uuid.clone()
        };
        let stored = uuid.as_deref().is_some_and(|uuid| self.inner.admin_store.lock().ok()
            .and_then(|store| store.0.get(&uuid.to_ascii_lowercase()).copied()).unwrap_or(false));
        let administrator = can_become_admin && stored;
        self.set_admin(id, administrator)?;
        Ok(administrator)
    }

    pub fn can_become_admin(&self, id: ConnectionId) -> bool {
        self.inner.sessions.lock().ok().and_then(|values| values.get(&id).map(|s| s.can_become_admin)).unwrap_or(false)
    }

    pub fn set_admin_command_policy(&self, allow_admin_commands: bool, from_anyone: bool) {
        self.inner.allow_admin_commands.store(allow_admin_commands, Ordering::Release);
        self.inner.allow_admin_commands_from_anyone.store(from_anyone, Ordering::Release);
    }

    /// CommandProcessor::adminCheck: `None` when allowed, else the Vanilla
    /// refusal text.
    pub fn admin_check(&self, id: ConnectionId, description: &str) -> Option<String> {
        if !self.inner.allow_admin_commands.load(Ordering::Acquire) {
            return Some("Admin commands disabled on this server.".to_owned());
        }
        if !self.inner.allow_admin_commands_from_anyone.load(Ordering::Acquire) && !self.is_administrator(id) {
            return Some(format!("Insufficient privileges to {description}."));
        }
        None
    }

    /// CommandProcessor::admin: the Player's own `/admin` toggle.
    pub fn toggle_own_admin(&self, id: ConnectionId) -> Result<String> {
        if !self.can_become_admin(id) {
            return Ok("Insufficient privileges to make self admin.".to_owned());
        }
        if !self.inner.allow_admin_commands.load(Ordering::Acquire) {
            return Ok("Admin commands disabled on this server.".to_owned());
        }
        let was_admin = self.is_administrator(id);
        self.set_admin(id, !was_admin)?;
        self.send_client_context(id, Some(!was_admin), None)?;
        let nick = self.snapshot(id).and_then(|s| s.player_name).unwrap_or_default();
        Ok(if was_admin {
            format!("Admin privileges taken away from {nick}")
        } else {
            format!("Admin privileges now given to player {nick}")
        })
    }

    pub fn set_ghost(&self, id: ConnectionId, enabled: bool) -> Result<bool> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.ghost = enabled;
        Ok(session.ghost)
    }

    /// Send a ClientContextUpdate. The team element is always included
    /// (updated first when `team` is given) because the stock client re-applies
    /// the context team to its Player on every update.
    pub fn send_client_context(
        &self,
        id: ConnectionId,
        administrator: Option<bool>,
        team: Option<crate::combat::EntityDamageTeam>,
    ) -> Result<()> {
        let (current, upgrades, navigation) = {
            let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
            if let Some(team) = team { session.team = team; }
            (session.team, session.ship_upgrades.clone(), navigation_of(session))
        };
        self.send_packet(id, crate::network::rust_world::client_context_update_nav(administrator, Some(current), upgrades.as_ref(), Some(&navigation), &[]))
    }

    /// The writer emits the final context directly between WorldStop and
    /// ServerDisconnect. Enqueuing onto its own bounded channel can deadlock
    /// or leave the update behind the terminal disconnect command.
    pub(crate) fn final_client_context_packet(&self, id: ConnectionId, ship_chunks: &[u8]) -> Result<Option<PacketGroup>> {
        let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let Some(session) = sessions.get(&id) else { return Ok(None); };
        // Before ConnectSuccess the stock client has no ClientContext yet.
        Ok((session.handshake_state == HandshakeState::Connected).then(||
            crate::network::rust_world::client_context_update_ship(Some(session.administrator), Some(session.team), session.ship_upgrades.as_ref(), Some(&navigation_of(session)), &[], ship_chunks)))
    }

    /// ClientContextUpdate carrying a JsonRpc reply (with the team element,
    /// see `send_client_context`).
    pub fn send_client_context_rpc(&self, id: ConnectionId, rpc: &[u8]) -> Result<()> {
        let (team, upgrades, navigation) = {
            let sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
            let session = sessions.get(&id).with_context(|| format!("unknown connection {id}"))?;
            (session.team, session.ship_upgrades.clone(), navigation_of(session))
        };
        self.send_packet(id, crate::network::rust_world::client_context_update_nav(None, Some(team), upgrades.as_ref(), Some(&navigation), rpc))
    }

    pub fn set_pvp(&self, id: ConnectionId, enabled: bool) -> Result<()> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.pvp = enabled;
        Ok(())
    }

    pub fn ghost(&self, id: ConnectionId) -> Result<bool> {
        self.snapshot(id).map(|session| session.ghost).with_context(|| format!("unknown connection {id}"))
    }

    pub fn set_spectator(&self, id: ConnectionId, enabled: bool) -> Result<SpectatorMode> {
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.spectator.enabled = enabled;
        Ok(session.spectator)
    }

    pub fn set_spectator_fly_speed(&self, id: ConnectionId, fly_speed: f32) -> Result<SpectatorMode> {
        if !fly_speed.is_finite() || !(0.05..=32.0).contains(&fly_speed) {
            bail!("spectator fly speed must be finite and between 0.05 and 32.0");
        }
        let mut sessions = self.inner.sessions.lock().map_err(|_| anyhow::anyhow!("session registry poisoned"))?;
        let session = sessions.get_mut(&id).with_context(|| format!("unknown connection {id}"))?;
        session.spectator.fly_speed = fly_speed;
        Ok(session.spectator)
    }

    pub fn spectator(&self, id: ConnectionId) -> Result<SpectatorMode> {
        self.snapshot(id).map(|session| session.spectator).with_context(|| format!("unknown connection {id}"))
    }

    pub fn player_location_json(&self, id: ConnectionId) -> Result<JsonValue> {
        let session = self.snapshot(id).with_context(|| format!("unknown connection {id}"))?;
        let camera = if session.client_state_initialized && !session.client_window.is_empty() {
            Some(session.client_window.center())
        } else { None };
        Ok(json!({
            "connectionId": id,
            "world": session.world,
            "worldAcknowledged": session.acknowledged,
            "x": camera.map(|value| value.x),
            "y": camera.map(|value| value.y),
            "position": camera.map(|value| [value.x, value.y]),
            "positionDecoded": false,
            "positionObserved": camera.is_some(),
            "positionSource": camera.map(|_| "cameraWindowCenter"),
            "playerEntityId": session.client_player_entity_id,
            "clientWindow": session.client_window,
            "activeSectors": session.streamed_sectors,
            "sectorTransmissions": session.sector_transmissions,
            "permissions": session.permissions,
            "ghost": session.ghost,
            "spectator": session.spectator,
        }))
    }
}

fn apply_inventory_report(state: &mut SessionState, report: &PlayerInventoryReconcileReport) {
    state.inventory_revision = report.revision;
    state.primary_held_item = report.primary_held_item.as_ref().map(|item| item.name().to_owned());
    state.secondary_held_item = report.secondary_held_item.as_ref().map(|item| item.name().to_owned());
}

fn replace_active_hand(
    current: &mut Option<ActiveHandRuntime>,
    slot: Option<PlayerInventorySlot>,
    descriptor: Option<ItemDescriptor>,
    registry: &ActiveItemRegistry,
    owner_entity_id: i32,
    hand: ActiveItemHand,
) -> Option<RetainedActiveItemStorage> {
    if current.as_ref().is_some_and(|current| {
        current.slot == slot
            && current.owner_entity_id == owner_entity_id
            && descriptor.as_ref() == Some(current.runtime.descriptor())
    }) {
        return None;
    }

    let retained = current.take().and_then(|mut previous| {
        let slot = previous.slot.take()?;
        let expected = previous.runtime.descriptor().clone();
        match previous.runtime.shutdown() {
            Ok(Some(storage)) => Some(RetainedActiveItemStorage { slot, expected, storage }),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    item = previous.runtime.descriptor().name(),
                    hand = previous.runtime.hand().name(),
                    error = %format!("{error:#}"),
                    "failed to shut down replaced ActiveItem runtime"
                );
                None
            }
        }
    });

    let Some(descriptor) = descriptor else { return retained; };
    // Vanilla: a Player is client-master, so the scripts of the items in its
    // hands run on the client only (Player::update -> ToolUser). The server
    // never instantiates them; doing so here only produced failures for every
    // scripted weapon. Kept behind a switch for the planned server-side
    // ActiveItem host (NPC weapons use the same runtime).
    if !SERVER_RUNS_PLAYER_ACTIVE_ITEMS {
        let _ = (registry, owner_entity_id, hand, slot);
        return retained;
    }
    match ActiveItemRuntime::load(registry, descriptor.clone(), owner_entity_id, hand) {
        Ok(Some(runtime)) => {
            tracing::debug!(
                owner_entity_id,
                item = runtime.descriptor().name(),
                hand = runtime.hand().name(),
                "initialized server-master ActiveItem script runtime"
            );
            *current = Some(ActiveHandRuntime { slot, owner_entity_id, runtime });
        }
        Ok(None) => {},
        Err(error) => {
            let error_text = format!("{error:#}");
            crate::starbound_lua::gameplay::report::record_error(
                crate::starbound_lua::gameplay::report::classify_error(&error_text),
                "ActiveItem",
                descriptor.name(),
                &error_text,
            );
            tracing::warn!(
                owner_entity_id,
                item = descriptor.name(),
                hand = hand.name(),
                error = %error_text,
                "ActiveItem could not initialize with the currently admitted Lua capability surface"
            );
        },
    }
    retained
}

/// See the Player ActiveItem note in the hand-runtime refresh.
const SERVER_RUNS_PLAYER_ACTIVE_ITEMS: bool = false;

fn snapshot(id: ConnectionId, state: SessionState) -> SessionSnapshot {
    SessionSnapshot {
        connection_id: id,
        remote: state.remote,
        player_name: state.player_name,
        player_uuid: state.player_uuid,
        species: state.species,
        account: state.account,
        handshake_state: state.handshake_state,
        world: state.world,
        acknowledged: state.acknowledged,
        administrator: state.administrator,
        can_become_admin: state.can_become_admin,
        ghost: state.ghost,
        pvp: state.pvp,
        spectator: state.spectator,
        permissions: state.permissions.iter().cloned().collect(),
        client_window: state.world_client_state.window,
        client_player_entity_id: state.world_client_state.player_entity_id,
        semantic_player_entity_id: state.semantic_player_entity_id,
        client_state_initialized: state.world_client_state.initialized,
        streamed_sectors: state.streamed_sectors.len(),
        sector_transmissions: state.sector_transmissions,
        ship_chunk_count: state.ship_chunks.len(),
        ship_chunk_bytes: state.ship_chunks.iter().map(|(key, value)| key.len().saturating_add(value.len())).sum(),
        ship_level: state.ship_upgrades.as_ref().map_or(0, |upgrades| upgrades.ship_level),
        intro_complete: state.intro_complete,
        inventory_wire_initialized: state.player_inventory_wire.is_some(),
        inventory_revision: state.inventory_revision,
        primary_held_item: state.primary_held_item,
        secondary_held_item: state.secondary_held_item,
    }
}

fn normalize_permission(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if value == "*" {
        return Ok(value);
    }
    let base = value.strip_suffix(".*").unwrap_or(&value);
    let valid = !base.is_empty()
        && !base.contains('*')
        && base.split('.').all(|segment| {
            !segment.is_empty()
                && segment.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
        });
    if !valid {
        bail!("invalid command permission '{value}'");
    }
    Ok(value)
}

fn permission_matches(grants: &BTreeSet<String>, requested: &str) -> bool {
    if grants.contains("*") || grants.contains(requested) {
        return true;
    }
    let mut prefix = requested;
    while let Some((parent, _)) = prefix.rsplit_once('.') {
        if grants.contains(&format!("{parent}.*")) {
            return true;
        }
        prefix = parent;
    }
    false
}

fn chat_receive(
    context_mode: u8,
    channel_name: &str,
    from_connection: u16,
    from_nick: &str,
    text: &str,
) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_u8(context_mode);
    writer.write_string(channel_name);
    writer.write_u16(from_connection);
    writer.write_string(from_nick);
    writer.write_string("");
    writer.write_string(text);
    PacketGroup { packet_type: PacketType::ChatReceive, payload: writer.into_inner() }
}

fn new_server_uuid(asset_digest: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"Unbound Flux server UUID v1");
    hasher.update(asset_digest.as_bytes());
    hasher.update(crate::runtime::process_id().to_be_bytes());
    hasher.update(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_be_bytes(),
    );
    let digest = hasher.finalize();
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&digest[..16]);
    uuid
}

pub fn load_or_create_server_uuid(universe_directory: &Path, asset_digest: &str) -> Result<[u8; 16]> {
    fs::create_dir_all(universe_directory)
        .with_context(|| format!("create Universe directory {}", universe_directory.display()))?;
    let path = universe_directory.join("server.uuid");
    if path.exists() {
        let text = fs::read_to_string(&path)
            .with_context(|| format!("read server UUID {}", path.display()))?;
        return parse_uuid_hex(text.trim()).context("parse persisted server UUID");
    }

    // An imported Vanilla universe keeps its UUID: Players store their
    // teleport bookmarks and star map under it.
    let vanilla = crate::universe::settings::vanilla_universe_settings(universe_directory)?
        .and_then(|settings| settings.get("uuid").and_then(serde_json::Value::as_str).map(parse_uuid_hex)).transpose()?;
    let uuid = vanilla.unwrap_or_else(|| new_server_uuid(asset_digest));
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, uuid_hex(uuid))
        .with_context(|| format!("write temporary server UUID {}", temporary.display()))?;
    fs::rename(&temporary, &path)
        .with_context(|| format!("publish server UUID {}", path.display()))?;
    Ok(uuid)
}

pub fn uuid_hex(uuid: [u8; 16]) -> String {
    uuid.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_uuid_hex(value: &str) -> Result<[u8; 16]> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("UUID must contain exactly 32 hexadecimal characters");
    }
    let mut output = [0u8; 16];
    for (index, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_notice_is_a_stock_whisper_with_no_fake_duration_field() {
        let packet = chat_receive(3, "", 0, "Flux", "Harvest complete");
        let mut reader = crate::network::protocol::data_stream::DataReader::new(&packet.payload);
        assert_eq!(reader.read_u8().unwrap(), 3); // MessageContext::Whisper
        assert_eq!(reader.read_string().unwrap(), "");
        assert_eq!(reader.read_u16().unwrap(), 0);
        assert_eq!(reader.read_string().unwrap(), "Flux");
        assert_eq!(reader.read_string().unwrap(), "");
        assert_eq!(reader.read_string().unwrap(), "Harvest complete");
        reader.finish().unwrap();
    }

    #[test]
    fn connection_lifetime_expires_independently_of_role_and_id_reuse() {
        let hub=SessionHub::new([1;16],4);let id=hub.allocate("127.0.0.1:42".parse().unwrap()).unwrap();
        let token=hub.connection_lifetime(id).unwrap();assert!(token.load(Ordering::Acquire));
        hub.set_admin(id,true).unwrap();hub.set_admin(id,false).unwrap();assert!(token.load(Ordering::Acquire));
        hub.remove(id);assert!(!token.load(Ordering::Acquire));
        hub.inner.next_connection_id.store(id,Ordering::Relaxed);
        let new_id=hub.allocate("127.0.0.1:43".parse().unwrap()).unwrap();assert_eq!(new_id,id);
        assert!(!Arc::ptr_eq(&token,&hub.connection_lifetime(new_id).unwrap()));
    }
    #[test]
    fn player_retirement_clears_only_its_own_semantic_and_client_ids() {
        let hub=SessionHub::new([1;16],4);let id=hub.allocate("127.0.0.1:42".parse().unwrap()).unwrap();
        {let mut sessions=hub.inner.sessions.lock().unwrap();let s=sessions.get_mut(&id).unwrap();
            s.semantic_player_entity_id=-4;s.world_client_state.player_entity_id=-4;}
        hub.retire_player_entity(id,-5).unwrap();assert_eq!(hub.snapshot(id).unwrap().semantic_player_entity_id,-4);
        hub.retire_player_entity(id,-4).unwrap();let s=hub.snapshot(id).unwrap();
        assert_eq!(s.semantic_player_entity_id,0);assert_eq!(s.client_player_entity_id,0);
    }
    #[test]
    fn runtime_modes_are_validated() {
        let hub = SessionHub::new([7; 16], 4);
        let id = hub.allocate("127.0.0.1:21025".parse().unwrap()).unwrap();
        assert!(hub.set_ghost(id, true).unwrap());
        assert!(hub.set_spectator(id, true).unwrap().enabled);
        assert_eq!(hub.set_spectator_fly_speed(id, 2.5).unwrap().fly_speed, 2.5);
        assert!(hub.set_spectator_fly_speed(id, 0.0).is_err());
    }

    #[test]
    fn command_permissions_support_hierarchical_wildcards_and_persistence() {
        let root = std::env::temp_dir().join(format!(
            "flux-command-permissions-{}-{}",
            crate::runtime::process_id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = root.join("permissions.json");

        let hub = SessionHub::new([8; 16], 4);
        hub.load_permission_store(&store).unwrap();
        let id = hub.allocate("127.0.0.1:21026".parse().unwrap()).unwrap();
        hub.register_identity(
            id,
            "Builder".into(),
            "00112233445566778899aabbccddeeff".into(),
            "human".into(),
            String::new(),
        )
        .unwrap();
        hub.grant_permission(id, "worldtools.*").unwrap();
        assert!(hub.has_permission(id, "worldtools.admin").unwrap());
        assert!(!hub.has_permission(id, "other.admin").unwrap());

        let reloaded = SessionHub::new([9; 16], 4);
        reloaded.load_permission_store(&store).unwrap();
        let reloaded_id = reloaded.allocate("127.0.0.1:21027".parse().unwrap()).unwrap();
        reloaded
            .register_identity(
                reloaded_id,
                "Builder".into(),
                "00112233445566778899aabbccddeeff".into(),
                "human".into(),
                String::new(),
            )
            .unwrap();
        assert!(reloaded.has_permission(reloaded_id, "worldtools.admin").unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }


    #[test]
    fn sector_subscription_reenters_sectors_after_they_leave_visibility() {
        let hub = SessionHub::new([10; 16], 4);
        let id = hub.allocate("127.0.0.1:21028".parse().unwrap()).unwrap();
        hub.enter_world(id, "CelestialWorld:1:2:3:4".into()).unwrap();
        hub.initialize_sector_subscription(
            id,
            [SectorPos::new(0, 2), SectorPos::new(1, 2)],
        )
        .unwrap();

        let next = [SectorPos::new(1, 2), SectorPos::new(2, 2)]
            .into_iter()
            .collect::<BTreeSet<_>>();
        let delta = hub.sector_subscription_delta(id, &next).unwrap();
        assert_eq!(delta.entered, [SectorPos::new(2, 2)]);
        assert_eq!(delta.left, [SectorPos::new(0, 2)]);
        assert_eq!(delta.active, 2);
        hub.commit_sector_subscription(id, next, delta.entered.len()).unwrap();

        let returned = [SectorPos::new(0, 2), SectorPos::new(1, 2)]
            .into_iter()
            .collect::<BTreeSet<_>>();
        let delta = hub.sector_subscription_delta(id, &returned).unwrap();
        assert_eq!(delta.entered, [SectorPos::new(0, 2)]);
        assert_eq!(delta.left, [SectorPos::new(2, 2)]);
        hub.commit_sector_subscription(id, returned, delta.entered.len()).unwrap();

        let snapshot = hub.snapshot(id).unwrap();
        assert_eq!(snapshot.streamed_sectors, 2);
        assert_eq!(snapshot.sector_transmissions, 4);
    }

    #[test]
    fn uuid_hex_round_trips() {
        let uuid = [0x5a; 16];
        assert_eq!(parse_uuid_hex(&uuid_hex(uuid)).unwrap(), uuid);
    }

    /// Vanilla UniverseServer/CommandProcessor admin rules: eligible Players
    /// start non-admin, `/admin` toggles, the state survives reconnects, and
    /// a stored admin state is dropped when the Player is no longer eligible.
    #[test]
    fn vanilla_admin_toggle_persists_and_requires_eligibility() {
        let dir = std::env::temp_dir().join(format!("flux-admin-store-{}-{}", crate::runtime::process_id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let store = dir.join("player-admin-states.json");
        let uuid = "00112233445566778899aabbccddeeff";
        let receivers = std::cell::RefCell::new(Vec::new());
        let login = |hub: &SessionHub, eligible: bool| {
            let id = hub.allocate("127.0.0.1:42".parse().unwrap()).unwrap();
            let (tx, rx) = async_channel::bounded(32);
            receivers.borrow_mut().push(rx);
            hub.register_writer(id, tx).unwrap();
            hub.register_identity(id, "Alice".into(), uuid.into(), "human".into(), "".into()).unwrap();
            let admin = hub.login_admin(id, eligible).unwrap();
            (id, admin)
        };

        let hub = SessionHub::new([1; 16], 4);
        hub.load_admin_store(&store).unwrap();
        let (id, admin) = login(&hub, false);
        assert!(!admin);
        assert_eq!(hub.toggle_own_admin(id).unwrap(), "Insufficient privileges to make self admin.");
        assert!(!hub.is_administrator(id));
        assert_eq!(hub.admin_check(id, "spawn items").as_deref(), Some("Insufficient privileges to spawn items."));
        hub.remove(id);

        let (id, admin) = login(&hub, true);
        assert!(!admin, "eligible Players start non-admin");
        assert_eq!(hub.toggle_own_admin(id).unwrap(), "Admin privileges now given to player Alice");
        assert!(hub.is_administrator(id));
        assert!(hub.admin_check(id, "spawn items").is_none());
        hub.remove(id);

        let reloaded = SessionHub::new([1; 16], 4);
        reloaded.load_admin_store(&store).unwrap();
        let (id, admin) = login(&reloaded, true);
        assert!(admin, "isAdmin restored like <uuid>.clientcontext");
        assert_eq!(reloaded.toggle_own_admin(id).unwrap(), "Admin privileges taken away from Alice");
        reloaded.set_admin(id, true).unwrap();
        reloaded.remove(id);
        let (id, admin) = login(&reloaded, false);
        assert!(!admin, "stored admin reset when not eligible");
        reloaded.remove(id);
        let (_, admin) = login(&reloaded, true);
        assert!(!admin, "the reset is persisted");

        let disabled = SessionHub::new([1; 16], 4);
        disabled.set_admin_command_policy(false, false);
        let (id, _) = login(&disabled, true);
        assert_eq!(disabled.toggle_own_admin(id).unwrap(), "Admin commands disabled on this server.");
        assert_eq!(disabled.admin_check(id, "spawn items").as_deref(), Some("Admin commands disabled on this server."));
        let anyone = SessionHub::new([1; 16], 4);
        anyone.set_admin_command_policy(true, true);
        let (id, _) = login(&anyone, false);
        assert!(anyone.admin_check(id, "spawn items").is_none(), "allowAdminCommandsFromAnyone");
        let _ = fs::remove_dir_all(dir);
    }
}
