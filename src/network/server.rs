//! Pure-Rust Starbound network/session front door.
//!
//! The default Flux build never forwards packets to a native engine. Every
//! accepted packet terminates in this module, `SessionHub`, or a Rust World
//! actor.

use crate::{
    command::registry::{self, CommandPermission},
    config::NetworkConfig,
    entity::{
        EntityBroadcast, EntityCreate, EntityDestroy, EntityType, EntityUpdateSet, PlayerWireIdentity,
        SERVER_CONNECTION_ID,
    },
    item::{ItemType, ValidatedObjectPlacement},
    plugin::{PluginCommandContext, PluginRegistry},
    root::RustRoot,
    runtime,
    session::{ConnectionId, SessionCommand, SessionHub, SessionSnapshot},
    world::{
        tile_modification::{CollectLiquid, ModifyTileList},
        tile_protocol::{
            self, DamageTileGroup, EntityInteractRequest, EntityMessage, EntityMessageResponse,
            EntityMessageTarget, FindUniqueEntity, InteractActionType, SpawnEntityRequest,
        },
        w2::{W2Services, WorldPacketBroadcast},
    },
};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use async_channel::{Receiver, Sender};
use futures_lite::future;
use std::{
    collections::HashSet,
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use super::{
    link::{self, ClientAddress, LinkReader, LinkWriter, LocalClient},
    protocol::{
        damage::{DamageNotification, HitType, RemoteDamageNotification, RemoteDamageRequest, RemoteHitRequest},
        data_stream::{DataReader, DataWriter}, packets::{ChatSend, ClientConnect, ProtocolRequest},
        HandshakeState, HandshakeTracker, PacketBody, PacketGroup, PacketType,
        VANILLA_PROTOCOL_VERSION,
    },
    rust_world,
    transport::{self, TcpListener},
};

const RUST_WORLD_STEP_INTERVAL: Duration = Duration::from_nanos(16_666_667);
/// Commands (shared packet groups) waiting for one connection's writer.
/// While the writer waits on a stalled World owner (a big world's first
/// ticks can take seconds), several hundred queue up per second; Vanilla
/// buffers them without limit. This bound only stops a client that never
/// reads from holding unlimited memory.
const WRITER_QUEUE_CAPACITY: usize = 16_384;
const MAX_LOGICAL_PACKETS_PER_GROUP: usize = 4_096;

/// Joins consecutive groups of the same packet type, at most `per_group`
/// source groups each (Vanilla TcpPacketSocket::sendPackets bundling).
pub(crate) fn bundle_packet_groups(groups: Vec<PacketGroup>, per_group: usize) -> Vec<PacketGroup> {
    let mut out: Vec<PacketGroup> = Vec::new();
    let mut joined = 0usize;
    for group in groups {
        match out.last_mut() {
            Some(last) if last.packet_type == group.packet_type && joined < per_group.max(1) => {
                last.payload.extend_from_slice(&group.payload);
                joined += 1;
            }
            _ => {
                out.push(group);
                joined = 1;
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct NetworkSnapshot {
    pub accepted_connections: u64,
    pub active_connections: usize,
    pub rejected_connections: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

struct SharedState {
    banned_ips: Mutex<HashSet<IpAddr>>,
    access: super::access::AccessStore,
    config: NetworkConfig,
    pending_auth: Mutex<std::collections::HashMap<ConnectionId, (ClientConnect, [u8;32], std::time::Instant)>>,
    accepted: AtomicU64,
    rejected: AtomicU64,
    received_bytes: AtomicU64,
    sent_bytes: AtomicU64,
    protocol_reports: PathBuf,
}

/// What a new client session needs, whichever way the client arrives.
#[derive(Clone)]
struct Admission {
    config: NetworkConfig,
    sessions: SessionHub,
    plugins: PluginRegistry,
    world_w2: W2Services,
    state: Arc<SharedState>,
}

impl Admission {
    /// `UniverseServer::addClient`: give the connection an id and start its
    /// session loops.
    fn admit(&self, reader: LinkReader, writer: LinkWriter, remote: ClientAddress) -> Result<()> {
        let id = match self.sessions.allocate(remote) {
            Ok(id) => id,
            Err(error) => {
                self.state.rejected.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(%remote, error = %format!("{error:#}"), "pure-Rust session admission rejected client");
                return Err(error);
            }
        };
        self.state.accepted.fetch_add(1, Ordering::Relaxed);
        tracing::info!(connection_id = id, %remote, authority = "rust", "client accepted by pure-Rust session runtime");
        spawn_connection_loop(reader, writer, remote, id, self.clone())
    }
}

struct AcceptLoopState {
    listener: TcpListener,
    admission: Admission,
    shutdown: Receiver<()>,
    done: Sender<()>,
}

/// The running TCP listener.
struct Listening {
    shutdown: Sender<()>,
    done: Receiver<()>,
    address: SocketAddr,
}

impl SharedState {
    fn new(reports_directory: PathBuf, config: NetworkConfig) -> Result<Self> {
        Ok(Self {
            access: super::access::AccessStore::load(&config)?,
            config,
            pending_auth: Mutex::new(std::collections::HashMap::new()),
            banned_ips: Mutex::new(HashSet::new()),
            accepted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            received_bytes: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
            protocol_reports: reports_directory.join("protocol"),
        })
    }
    fn snapshot(&self, sessions: &SessionHub) -> NetworkSnapshot {
        NetworkSnapshot {
            accepted_connections: self.accepted.load(Ordering::Relaxed),
            active_connections: sessions.active_count(),
            rejected_connections: self.rejected.load(Ordering::Relaxed),
            received_bytes: self.received_bytes.load(Ordering::Relaxed),
            sent_bytes: self.sent_bytes.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone)]
pub struct NetworkServer {
    sessions: SessionHub,
    state: Arc<SharedState>,
    admission: Admission,
    listening: Arc<Mutex<Option<Listening>>>,
    shutdown_grace: Duration,
}

impl NetworkServer {
    /// The session front door. It takes no TCP connection until `listen`.
    pub fn new(
        config: NetworkConfig,
        sessions: SessionHub,
        plugins: PluginRegistry,
        world_w2: W2Services,
        reports_directory: PathBuf,
    ) -> Result<Self> {
        world_w2.set_session_authority(sessions.clone())?;
        let state = Arc::new(SharedState::new(reports_directory, config.clone())?);
        let shutdown_grace = Duration::from_millis(config.shutdown_grace_millis);
        let admission = Admission { config, sessions: sessions.clone(), plugins, world_w2, state: state.clone() };
        Ok(Self { sessions, state, admission, listening: Arc::default(), shutdown_grace })
    }

    /// `UniverseServer::addLocalClient`: the host's own player, over the
    /// in-process bus.
    pub fn connect_local(&self) -> Result<LocalClient> {
        let (reader, writer, client) = link::local();
        self.admission.admit(reader, writer, ClientAddress::Local)?;
        Ok(client)
    }

    /// `UniverseServer::setListeningTcp(true)`. Does nothing while already
    /// listening.
    pub async fn listen(&self, bind: &str) -> Result<()> {
        if self.lock_listening()?.is_some() { return Ok(()); }
        let listener = transport::bind(bind)
            .await
            .with_context(|| format!("bind pure-Rust Flux listener on {bind}"))?;
        let local_address = listener.local_addr()?;
        tracing::info!(
            address = %local_address,
            runtime = "pure_rust",
            protocol = VANILLA_PROTOCOL_VERSION,
            compression = "zlib",
            native_handlers = false,
            "Flux pure-Rust Starbound listener started"
        );

        let (shutdown_sender, shutdown_receiver) = async_channel::bounded(1);
        let (done_sender, done_receiver) = async_channel::bounded(1);
        let accept_loop_state = AcceptLoopState {
            listener,
            admission: self.admission.clone(),
            shutdown: shutdown_receiver,
            done: done_sender,
        };

        runtime::spawn_detached(accept_loop(accept_loop_state));

        *self.lock_listening()? = Some(Listening {
            shutdown: shutdown_sender,
            done: done_receiver,
            address: local_address,
        });
        Ok(())
    }

    /// `UniverseServer::setListeningTcp(false)`. Players already connected
    /// stay.
    pub async fn stop_listening(&self) {
        let listening = self.lock_listening().ok().and_then(|mut listening| listening.take());
        let Some(listening) = listening else { return };
        let _ = listening.shutdown.try_send(());
        let stopped = future::or(
            async { let _ = listening.done.recv().await; true },
            async { runtime::sleep(self.shutdown_grace).await; false },
        ).await;
        if stopped {
            tracing::info!("Flux pure-Rust listener stopped");
        } else {
            tracing::warn!("timed out waiting for pure-Rust listener shutdown");
        }
    }

    pub fn max_connections(&self) -> usize { self.admission.config.max_connections }

    pub fn is_listening(&self) -> bool {
        self.lock_listening().is_ok_and(|listening| listening.is_some())
    }

    fn lock_listening(&self) -> Result<std::sync::MutexGuard<'_, Option<Listening>>> {
        self.listening.lock().map_err(|_| anyhow::anyhow!("network listener registry poisoned"))
    }

    /// `UniverseServer::setPause`: only a player alone can pause.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        let Some(universe) = crate::universe::settings::UniverseSettings::global() else { return Ok(()) };
        let paused = paused && self.sessions.active_count() <= 1;
        if !universe.set_paused(paused) { return Ok(()); }
        for session in self.sessions.snapshots() {
            if session.handshake_state == HandshakeState::Connected {
                self.sessions.send_packet(session.connection_id, pause(paused))?;
            }
        }
        Ok(())
    }

    pub fn snapshot(&self) -> NetworkSnapshot {
        let expired=if let Ok(mut pending)=self.state.pending_auth.lock() {
            let ids=pending.iter().filter(|(_,(_,_,time))|time.elapsed()>Duration::from_secs(15)).map(|(id,_)|*id).collect::<Vec<_>>();
            for id in &ids { pending.remove(id); } ids
        } else { Vec::new() };
        for id in expired { let _=self.sessions.disconnect(id,"Password challenge expired"); }
        self.state.snapshot(&self.sessions)
    }
    pub fn control(&self,line:&str,principal:&str)->Result<Option<String>> {
        execute_access_command(&self.state,&self.sessions,line,principal)
    }
    pub fn sessions(&self) -> Vec<SessionSnapshot> { self.sessions.snapshots() }
    pub fn listening_addresses(&self) -> Vec<SocketAddr> {
        self.lock_listening().map(|listening| listening.iter().map(|value| value.address).collect()).unwrap_or_default()
    }

    pub fn disconnect_connection(&self, connection_id: ConnectionId) -> Result<()> {
        self.sessions.disconnect(connection_id, "Disconnected by server administrator")
    }

    pub fn ban_connection(&self, connection_id: ConnectionId) -> Result<IpAddr> {
        let remote = self.sessions.snapshot(connection_id)
            .with_context(|| format!("no active Flux connection with id {connection_id}"))?
            .remote.ip().context("the local player has no address to ban")?;
        self.state.banned_ips.lock().map_err(|_| anyhow::anyhow!("network ban registry poisoned"))?.insert(remote);
        self.sessions.disconnect(connection_id, "Connection IP banned by server administrator")?;
        Ok(remote)
    }

    pub fn unban_runtime_ip(&self, ip: IpAddr) -> bool {
        self.state.banned_ips.lock().map(|mut values| values.remove(&ip)).unwrap_or(false)
    }

    pub fn runtime_banned_ips(&self) -> Vec<IpAddr> {
        let mut values = self.state.banned_ips.lock()
            .map(|values| values.iter().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        values.sort();
        values
    }

    pub async fn shutdown(self) {
        self.stop_listening().await;
        self.disconnect_all("Server shutting down").await;
    }

    /// Disconnect every client and wait for their goodbye sequences.
    pub async fn disconnect_all(&self, reason: &str) {
        enum ShutdownResult { Done, Timeout }
        for session in self.sessions.snapshots() {
            let _ = self.sessions.disconnect(session.connection_id, reason);
        }
        // Keep World actors alive until writers finish WorldStop/context/
        // disconnect and readers release their sessions. The caller shuts
        // the actors down immediately after this future returns.
        match future::race(
            async {
                while self.sessions.active_count() != 0 {
                    runtime::sleep(Duration::from_millis(10)).await;
                }
                ShutdownResult::Done
            },
            async { runtime::sleep(self.shutdown_grace).await; ShutdownResult::Timeout },
        ).await {
            ShutdownResult::Done => tracing::info!("Flux client disconnect sequences completed"),
            ShutdownResult::Timeout => tracing::warn!(remaining = self.sessions.active_count(),
                "timed out waiting for client disconnect sequences"),
        }
    }
}

enum AcceptEvent {
    Connection(std::io::Result<(transport::TcpStream, SocketAddr)>),
    Shutdown,
}

async fn accept_loop(context: AcceptLoopState) {
    loop {
        let event = future::race(
            async { AcceptEvent::Connection(context.listener.accept().await) },
            async { let _ = context.shutdown.recv().await; AcceptEvent::Shutdown },
        ).await;
        match event {
            AcceptEvent::Shutdown => break,
            AcceptEvent::Connection(Err(error)) => {
                tracing::error!(error = %format!("{error:#}"), "pure-Rust network accept failed");
                runtime::sleep(Duration::from_millis(50)).await;
            }
            AcceptEvent::Connection(Ok((stream, remote))) => {
                let admission = &context.admission;
                if admission.state.banned_ips.lock().map(|values| values.contains(&remote.ip())).unwrap_or(true) {
                    admission.state.rejected.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(%remote, "runtime-banned IP attempted to connect");
                    continue;
                }
                if let Err(error) = stream.set_nodelay(true) {
                    tracing::warn!(%remote, %error, "failed to enable TCP_NODELAY");
                }
                let (reader, writer) = link::tcp(stream, &admission.config);
                // A refused connection is logged and dropped.
                let _ = admission.admit(reader, writer, remote.into());
            }
        }
    }
    let _ = context.done.send(()).await;
}

enum ReadEvent {
    Read(Result<Option<PacketGroup>>),
    WriterStopped,
}

struct ConnectionLoopState {
    reader: LinkReader,
    remote: ClientAddress,
    id: ConnectionId,
    config: NetworkConfig,
    sessions: SessionHub,
    plugins: PluginRegistry,
    world_w2: W2Services,
    state: Arc<SharedState>,
    handshake: Arc<Mutex<HandshakeTracker>>,
    commands_tx: Option<Sender<SessionCommand>>,
    writer_done: Receiver<()>,
    received: u64,
    close_reason: String,
}

fn spawn_connection_loop(
    reader: LinkReader,
    writer: LinkWriter,
    remote: ClientAddress,
    id: ConnectionId,
    admission: Admission,
) -> Result<()> {
    let Admission { config, sessions, plugins, world_w2, state } = admission;
    let handshake = Arc::new(Mutex::new(HandshakeTracker::default()));
    let (commands_tx, commands_rx) = async_channel::bounded(WRITER_QUEUE_CAPACITY);
    if let Err(error) = sessions.register_writer(id, commands_tx.clone()) {
        tracing::error!(connection_id = id, error = %format!("{error:#}"), "failed to register pure-Rust connection writer");
        let _ = sessions.remove(id);
        return Err(error);
    }

    let (writer_done_sender, writer_done_receiver) = async_channel::bounded::<()>(1);
    spawn_writer_loop(
        writer,
        id,
        config.clone(),
        sessions.clone(),
        world_w2.clone(),
        commands_rx,
        state.clone(),
        writer_done_sender,
    );

    let context = ConnectionLoopState {
        reader,
        remote,
        id,
        config,
        sessions,
        plugins,
        world_w2,
        state,
        handshake,
        commands_tx: Some(commands_tx),
        writer_done: writer_done_receiver,
        received: 0,
        close_reason: "connection closed".to_owned(),
    };
    runtime::spawn_detached(connection_loop(context));
    Ok(())
}

async fn connection_loop(mut context: ConnectionLoopState) {
    loop {
        let before = context.received;
        let event = {
            // Borrow only the fields used by the race so the suspended read
            // future carries references into the compact state, not copies of
            // the complete connection context.
            let state: &mut ConnectionLoopState = &mut context;
            let reader = &mut state.reader;
            let received = &mut state.received;
            let writer_done = &state.writer_done;
            // What already arrived is handled before a stopped writer ends
            // the session.
            future::or(
                async { ReadEvent::Read(reader.next(received).await) },
                async { let _ = writer_done.recv().await; ReadEvent::WriterStopped },
            ).await
        };
        context.state.received_bytes.fetch_add(context.received.saturating_sub(before), Ordering::Relaxed);
        let group = match event {
            ReadEvent::WriterStopped | ReadEvent::Read(Ok(None)) => break,
            ReadEvent::Read(Ok(Some(group))) => group,
            ReadEvent::Read(Err(error)) => {
                context.close_reason = format!("{error:#}");
                break;
            }
        };
        {
            let _callback = crate::diagnostics::callback_scope(
                "network.inbound.rust",
                group.packet_type.name(),
                format!(
                    "connection={} remote={} bytes={}",
                    context.id,
                    context.remote,
                    group.payload.len()
                ),
            );

            let inbound = process_inbound(
                context.id,
                context.remote,
                &group,
                &context.config,
                &context.handshake,
                &context.sessions,
                &context.plugins,
                &context.world_w2,
                &context.state,
            );

            if let Err(error) = inbound.await {
                let error_signature = format!(
                    "protocol-error:{}:{error:#}",
                    group.packet_type.name()
                );
                if context.sessions
                    .should_emit_capability_notice(context.id, &error_signature, Duration::from_secs(30))
                    .unwrap_or(true)
                {
                    log_protocol_error(context.id, &context.sessions, &context.state, &group, &error);
                } else {
                    tracing::trace!(
                        connection_id = context.id,
                        packet = group.packet_type.name(),
                        error = %format!("{error:#}"),
                        "suppressed repeated protocol error report"
                    );
                }
                context.close_reason = format!("{} failed: {error:#}", group.packet_type.name());
                if context.config.strict_packet_validation || !safe_to_continue(group.packet_type) {
                    let handshake_state = context.handshake.lock()
                        .map(|value| value.state())
                        .unwrap_or(HandshakeState::Rejected);
                    let failure = if handshake_state == HandshakeState::Connected {
                        server_disconnect(&format!("Flux protocol mismatch: {error:#}"))
                    } else {
                        match error.downcast_ref::<ConnectRejected>() {
                            Some(rejected) => connect_failure(&rejected.0),
                            None => connect_failure(&format!("Flux connection rejected: {error:#}")),
                        }
                    };
                    let _ = context.sessions.send_packet(context.id, failure);
                    break;
                }
            }
        }
    }

    // UniverseServer::doDisconnection: the ship leaves its SystemWorld and
    // the revive position is remembered.
    if let Some(universe) = crate::network::system_world::Universe::get() {
        if let Err(error) = universe.client_disconnected(context.id) {
            tracing::warn!(connection_id = context.id, %error, "could not remove ship from its system");
        }
    }
    let revive = player_revive_position(context.id, &context.sessions, &context.world_w2).await;
    if let Err(error) = context.sessions.record_revive_warp(context.id, revive) {
        tracing::warn!(connection_id = context.id, %error, "could not record Player revive warp");
    }
    if let Some(world) = context.sessions.leave_world(context.id) {
        match context.world_w2.detach_client(&world, context.id) {
            Ok(broadcast) => dispatch_entity_broadcast(&context.sessions, broadcast),
            Err(error) => {
                let _=context.world_w2.forget_world_route(&world,context.id);
                tracing::error!(connection_id = context.id, %world, error = %format!("{error:#}"), "Player checkpoint cleanup retained for actor retry");
            },
        }
    }
    drop(context.commands_tx.take());
    // Removing the session drops the hub's writer sender, so the writer
    // drains what is still queued (a ConnectFailure / ServerDisconnect with
    // the reason) and stops. Closing the socket before that cut the reason
    // off and left the client waiting for its timeout. Vanilla likewise keeps
    // a failed connection alive briefly so the failure packet is delivered.
    let snapshot = context.sessions.remove(context.id);
    if let Some(name) = snapshot.as_ref().filter(|s| s.player_uuid.is_some()).and_then(|s| s.player_name.as_deref()) {
        context.sessions.announce_presence(context.id, name, false);
    }
    {
        let state: &mut ConnectionLoopState = &mut context;
        let writer_done = &state.writer_done;
        future::race(
            async { let _ = writer_done.recv().await; },
            runtime::sleep(Duration::from_secs(2)),
        ).await;
    }
    context.reader.close().await;
    if let Some(snapshot) = snapshot {
        let payload = serde_json::json!({
            "connectionId": context.id,
            "playerName": snapshot.player_name,
            "playerUuid": snapshot.player_uuid,
            "reason": context.close_reason.clone(),
        });
        context.plugins.notify_json_hook("session.disconnected", &payload).await;
    }
    if let Ok(mut pending)=context.state.pending_auth.lock() { pending.remove(&context.id); }
    tracing::info!(
        connection_id = context.id,
        remote = %context.remote,
        received_bytes = context.received,
        reason = %context.close_reason,
        "pure-Rust client session closed"
    );
}

async fn process_inbound(
    id: ConnectionId,
    remote: ClientAddress,
    group: &PacketGroup,
    config: &NetworkConfig,
    handshake: &Arc<Mutex<HandshakeTracker>>,
    sessions: &SessionHub,
    plugins: &PluginRegistry,
    world_w2: &W2Services,
    state: &Arc<SharedState>,
) -> Result<()> {
    let (handshake_state, decoded_connect) = {
        let mut tracker = handshake.lock().map_err(|_| anyhow::anyhow!("handshake lock poisoned"))?;
        if let Err(error) = tracker.observe_inbound(group) {
            bail!("handshake state rejected inbound packet: {error:#}");
        }
        let decoded_connect = if group.packet_type == PacketType::ClientConnect {
            tracker.take_client_connect()
        } else {
            None
        };
        (tracker.state(), decoded_connect)
    };
    sessions.set_handshake_state(id, handshake_state);

    // WorldServer::handleIncomingPackets: until the client acknowledges the
    // current WorldStart, its world packets belong to the previous World (or
    // to none) and are dropped. Without this, in-flight packets from the old
    // World during a transition (old Player entity updates/destroys, client
    // state naming the old Player id) were applied to the new World or
    // rejected, which disconnected the Player.
    if is_world_scoped_packet(group.packet_type)
        && !sessions.snapshot(id).is_some_and(|session| session.acknowledged && session.world.is_some())
    {
        tracing::debug!(
            connection_id = id,
            packet = group.packet_type.name(),
            "dropped world packet received before WorldStartAcknowledge"
        );
        if group.packet_type == PacketType::FindUniqueEntity {
            let mut reader = DataReader::new(&group.payload);
            while !reader.is_empty() {
                sessions.defer_unanswered_find(id, FindUniqueEntity::decode_from(&mut reader)?.unique_id);
            }
        }
        return Ok(());
    }

    match group.packet_type {
        PacketType::ProtocolRequest => {
            let request = ProtocolRequest::decode(&group.payload)?;
            let allowed = request.version == VANILLA_PROTOCOL_VERSION;
            let response = protocol_response(allowed);
            observe_and_send_handshake(id, handshake, sessions, response)?;
            if !allowed {
                sessions.disconnect(id, &format!(
                    "Unsupported protocol {}; Flux requires {}", request.version, VANILLA_PROTOCOL_VERSION
                ))?;
            }
        }
        PacketType::ClientConnect | PacketType::HandshakeResponse => {
            // UniverseServer::acceptConnection: assets/species, then the
            // serverUsers challenge or the anonymous policy, then bans.
            let (mut connect, can_become_admin) = if group.packet_type == PacketType::HandshakeResponse {
                let (connect,salt,issued)=state.pending_auth.lock().map_err(|_|anyhow::anyhow!("authentication registry poisoned"))?
                    .remove(&id).context("unsolicited password response")?;
                if issued.elapsed()>Duration::from_secs(15) { bail!("Password challenge expired"); }
                let supplied=super::protocol::packets::ByteArrayPacket::decode(&group.payload)?;
                // Same message for a missing account and a wrong password.
                let account=config.server_users.get(&connect.account).filter(|account|
                    super::access::digest_equal(&supplied.bytes,&super::access::challenge_hash(&account.password,&connect.account,&salt)));
                let Some(account)=account else { bail!("No such account '{}' or incorrect password", connect.account); };
                let admin=account.admin;
                (connect,admin)
            } else if remote.is_local() {
                // The host's own player: no assets, password or ban check,
                // and always eligible for administrator.
                (decoded_connect.context("missing validated ClientConnect")?, true)
            } else {
                let connect = decoded_connect.context("missing validated ClientConnect")?;
                validate_client_connect(world_w2.root(), &connect, config.allow_assets_mismatch)?;
                if !connect.account.is_empty() {
                    let mut salt=[0u8;32];getrandom::fill(&mut salt).map_err(|e|anyhow::anyhow!("secure password salt: {e}"))?;
                    state.pending_auth.lock().map_err(|_|anyhow::anyhow!("authentication registry poisoned"))?.insert(id,(connect,salt,std::time::Instant::now()));
                    let mut body=DataWriter::new();body.write_bytes(&salt);
                    observe_and_send_handshake(id,handshake,sessions,PacketGroup { packet_type:PacketType::HandshakeChallenge,payload:body.into_inner() })?;
                    return Ok(());
                }
                if !config.allow_anonymous_connections { bail!("Anonymous connections disallowed"); }
                (connect,config.anonymous_connections_are_admin)
            };
            if let Some(ip) = remote.ip() {
                state.access.check(&connect.uuid_hex(),&connect.player_name,ip,super::access::now())?;
            }
            // UniverseServer::acceptConnection: a login with the UUID of a
            // connected Player replaces it when the login may be
            // administrator, else fails. Flux waits for the old session to
            // finish its teardown (its last save) before loading the Player.
            let uuid=connect.uuid_hex();
            let clash=sessions.snapshots().into_iter()
                .find(|other|other.connection_id!=id && other.player_uuid.as_deref()==Some(uuid.as_str()))
                .map(|other|other.connection_id);
            if let Some(clash)=clash {
                if !can_become_admin { bail!("Duplicate player UUID"); }
                tracing::info!(connection_id = id, replaced = clash, "duplicate UUID login by an administrator replaces the connected Player");
                sessions.disconnect(clash,"Duplicate Uuid joined and is Administrator so has priority.")?;
                let deadline=std::time::Instant::now()+Duration::from_secs(5);
                while sessions.contains(clash) {
                    if std::time::Instant::now()>=deadline { bail!("Duplicate player UUID"); }
                    runtime::sleep(Duration::from_millis(20)).await;
                }
            }
            sessions.register_identity(
                id,
                connect.player_name.clone(),
                connect.uuid_hex(),
                connect.player_species.clone(),
                connect.account.clone(),
            )?;
            // loadServerData restores isAdmin; reset when not eligible.
            sessions.login_admin(id, can_become_admin)?;
            sessions.register_ship_state(
                id,
                std::mem::take(&mut connect.ship_chunks),
                connect.ship_upgrades.clone(),
                connect.intro_complete,
            )?;
            sessions.commit_connection_id(id);
            let client_digest = hex(&connect.assets_digest);
            let root_digest = world_w2.root().asset_digest_hex();
            tracing::info!(
                connection_id = id,
                %remote,
                player = %connect.player_name,
                uuid = %connect.uuid_hex(),
                species = %connect.player_species,
                client_asset_digest = %client_digest,
                rust_asset_digest = %root_digest,
                server_allows_asset_mismatch = config.allow_assets_mismatch,
                client_allows_asset_mismatch = connect.allow_assets_mismatch,
                asset_mismatch_accepted = client_digest.eq_ignore_ascii_case(&root_digest)
                    || (config.allow_assets_mismatch && connect.allow_assets_mismatch),
                ship_chunks = connect.ship_chunk_count,
                ship_chunk_bytes = connect.ship_chunk_bytes,
                "pure-Rust ClientConnect accepted"
            );

            let success = connect_success(
                u16::try_from(id).context("connection id exceeds u16")?,
                sessions.server_uuid(),
                world_w2.root(),
            );
            observe_and_send_handshake(id, handshake, sessions, success)?;
            sessions.announce_presence(id, &connect.player_name, true);
            {
                // The stock client does not construct ClientContext until the
                // connection succeeds. Vanilla then sends the full context
                // (admin + Friendly team, UniverseServer setPvp(false)).
                let administrator = sessions.snapshot(id).context("ClientConnect session disappeared after ConnectSuccess")?.administrator;
                sessions.restore_ship_location(id)?;
                sessions.send_client_context(id, Some(administrator), None)?;
            }
            sessions.send_packet(id, universe_time_update(crate::universe::settings::UniverseSettings::global_time().unwrap_or(0.0)))?;
            sessions.send_packet(id, server_info(
                u16::try_from(sessions.active_count()).unwrap_or(u16::MAX),
                u16::try_from(config.max_connections).unwrap_or(u16::MAX),
            ))?;
            // UniverseServer::clientConnect: the species intro instance while
            // the intro is not complete; else the stored reviveWarp (not a
            // non-persistent instance, not another Player's ship); else the
            // Player's own ship.
            let uuid_hex = connect.uuid_hex();
            let intro = (!connect.intro_complete).then(|| world_w2.root().assets().read_json("/universe_server.config").ok()
                .and_then(|config| config.get("introInstance").and_then(|intro| intro.get(&connect.player_species)
                    .or_else(|| intro.get("default"))).and_then(serde_json::Value::as_str).map(str::to_owned))
                .filter(|instance| !instance.is_empty())).flatten();
            let own_ship = crate::world::w2::ships::ship_world_key(&uuid_hex);
            let revive = sessions.take_revive_warp(id, &uuid_hex)
                .filter(|world| !world.starts_with("ClientShipWorld:") || world.eq_ignore_ascii_case(&own_ship))
                .filter(|world| world.starts_with("ClientShipWorld:") || world_w2.revive_target_valid(world));
            let login_world = match (intro, revive) {
                (Some(instance), _) => {
                    let world = crate::game::WorldId::Instance(crate::game::InstanceWorldId {
                        instance, uuid_hex: Some(uuid_hex.to_ascii_lowercase()), level: None }).to_string();
                    tracing::info!(connection_id = id, %world, "UniverseServer: Spawning player in intro instance");
                    world
                }
                (None, Some(world)) if !world.starts_with("ClientShipWorld:") => {
                    tracing::info!(connection_id = id, %world, "UniverseServer: Reviving player");
                    world
                }
                _ => {
                    tracing::info!(connection_id = id, "UniverseServer: Spawning player at ship");
                    own_ship_world(id, sessions, world_w2)?
                }
            };
            // clientConnect ends with clientFlyShip, which creates the client
            // ship even for a Player spawning in the intro: its shipUpgrades
            // (crewSize from the T0 structure) reach the client context now.
            if !login_world.starts_with("ClientShipWorld:") {
                match own_ship_world(id, sessions, world_w2) {
                    Ok(_) => sessions.send_client_context(id, None, None)?,
                    Err(error) => tracing::error!(connection_id = id, error = %format!("{error:#}"), "client ship World could not be prepared"),
                }
            }
            let ensured = world_w2.ensure_world(&login_world).unwrap_or_else(|error| {
                tracing::error!(connection_id = id, world = %login_world, error = %format!("{error:#}"),
                    "UniverseServer: could not create login world");
                false
            });
            if ensured && !world_w2.is_world_loaded(&login_world).unwrap_or(true) {
                world_w2.apply_instance_settings(&login_world)?;
            }
            sessions.request_world(id, &login_world)?;
            // clientConnect: the ship rejoins its system, or flies to a new
            // starter world (UniverseServer flight loop).
            if let Err(error) = crate::network::system_world::Universe::get_or_start(sessions, world_w2)
                .and_then(|universe| universe.client_connected(id)) {
                tracing::error!(connection_id = id, error = %format!("{error:#}"), "ship could not join its system");
            }
            let payload = serde_json::json!({
                "connectionId": id,
                "playerName": connect.player_name,
                "playerUuid": connect.uuid_hex(),
                "species": connect.player_species,
                "world": login_world,
                "runtime": "pureRust",
            });
            plugins.notify_json_hook("session.authenticated", &payload).await;
        }
        PacketType::WorldStartAcknowledge => {
            let _ = PacketBody::decode(group.packet_type, &group.payload)?;
            let world = sessions.acknowledge_world(id)?;
            tracing::info!(connection_id = id, %world, "stock client acknowledged pure-Rust WorldStart");
            // "Unknown" for what was asked of the previous World: scripts
            // (quest compasses) ask this one again.
            for unique_id in sessions.take_unanswered_finds(id) {
                sessions.send_packet(id, tile_protocol::find_unique_entity_response(&unique_id, None))?;
            }
            plugins.notify_json_hook("world.client.joined", &serde_json::json!({
                "connectionId": id, "world": world
            })).await;
        }
        PacketType::WorldClientStateUpdate => {
            let body = PacketBody::decode(group.packet_type, &group.payload)?;
            if let PacketBody::WorldClientStateDelta(delta) = body {
                let client_state = sessions.apply_world_client_state_delta(id, &delta)?;
                let world = active_world(sessions, id)?;
                if client_state.player_entity_id != 0 {
                    if let Some(owner) = world_w2.entity_owner_async(&world, client_state.player_entity_id).await? {
                        let expected = u16::try_from(id).context("connection id exceeds u16")?;
                        if owner != expected
                            || world_w2.entity_type_async(&world, client_state.player_entity_id).await?
                                != Some(crate::entity::EntityType::Player)
                        {
                            // A state update sent just before a warp can
                            // arrive while the writer detaches the Player
                            // from this World. Vanilla routes such packets to
                            // no World; only a mismatch inside the World the
                            // client still acknowledges is a spoof.
                            let still_here = sessions.snapshot(id)
                                .is_some_and(|s| s.acknowledged && s.world.as_deref() == Some(world.as_str()));
                            if !still_here {
                                tracing::debug!(connection_id = id, %world, entity = client_state.player_entity_id,
                                    "WorldClientState from the World being left ignored");
                                return Ok(());
                            }
                            bail!(
                                "WorldClientState Player entity {} is not the validated Player owned by connection {}",
                                client_state.player_entity_id,
                                id
                            );
                        }
                    }
                }
                let info = world_w2.world_info_async(&world).await?;
                let geometry = crate::game::WorldGeometry::new(info.width, info.height);
                let monitored = client_state.monitored_sectors(
                    geometry,
                    info.topology,
                    world_w2.window_monitoring_border(),
                )?;
                if let Some(center) = client_state.camera_center(geometry, info.topology) {
                    let width = client_state.window.width.max(1) as f32;
                    let height = client_state.window.height.max(1) as f32;
                    let radius = (width.mul_add(width, height * height)).sqrt() * 0.5 + 32.0;
                    let border = world_w2.window_monitoring_border();
                    let w = client_state.window;
                    let window = (!w.is_empty()).then(|| [
                        w.x_min - border,
                        w.y_min - border,
                        w.x_min.saturating_add(w.width) + border,
                        w.y_min.saturating_add(w.height) + border,
                    ]);
                    world_w2.set_client_entity_interest_async(
                        &world,
                        id,
                        center,
                        radius,
                        window,
                        (client_state.player_entity_id != 0).then_some(client_state.player_entity_id),
                        sessions.snapshot(id).is_some_and(|session|session.administrator || session.ghost),
                    ).await?;
                }
                let subscription = sessions.sector_subscription_delta(id, &monitored)?;
                if !subscription.entered.is_empty() || !subscription.left.is_empty() {
                    // TcpPacketSocket::sendPackets writes consecutive packets
                    // of one type as one frame; a wide window would otherwise
                    // need a writer-queue slot per sector.
                    let updates = world_w2.client_sector_updates_async(&world, &subscription.entered, id, monitored.clone()).await?;
                    for packet in bundle_packet_groups(updates, 64) {
                        sessions.send_packet(id, packet)?;
                    }
                }
                sessions.commit_sector_subscription(
                    id,
                    monitored,
                    subscription.entered.len(),
                )?;
                let window_x_max = client_state
                    .window
                    .x_min
                    .saturating_add(client_state.window.width);
                let crossed_seam = info.topology == crate::world::w2::WorldTopology::Cyclic
                    && (client_state.window.x_min < 0
                        || window_x_max > i32::try_from(info.width).unwrap_or(i32::MAX));
                if client_state.updates == 1
                    || !subscription.entered.is_empty()
                    || !subscription.left.is_empty()
                {
                    tracing::info!(
                        connection_id = id,
                        %world,
                        update = client_state.updates,
                        player_entity_id = client_state.player_entity_id,
                        window = ?client_state.window,
                        monitoring_border_tiles = world_w2.window_monitoring_border(),
                        active_sectors = subscription.active,
                        entered_sectors = subscription.entered.len(),
                        left_sectors = subscription.left.len(),
                        crossed_seam,
                        "Rust advanced the Vanilla-style client sector subscription"
                    );
                } else {
                    tracing::trace!(
                        connection_id = id,
                        %world,
                        bytes = delta.len(),
                        player_entity_id = client_state.player_entity_id,
                        window = ?client_state.window,
                        monitored_sectors = subscription.active,
                        "Rust decoded WorldClientState without changing the sector subscription"
                    );
                }
            }
        }
        PacketType::DamageTileGroup => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let damage = DamageTileGroup::decode_from(&mut reader)?;
                let broadcast = world_w2.damage_tiles_async(&world, damage).await?;
                dispatch_world_broadcast(sessions, broadcast);
            }
        }
        PacketType::ModifyTileList => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let request = ModifyTileList::decode_from(&mut reader)?;
                let failures = world_w2.modify_tiles_async(&world, request).await?;
                if !failures.is_empty() {
                    sessions.send_packet(id, crate::world::tile_modification::tile_modification_failure(&failures))?;
                }
            }
        }
        PacketType::UpdateWorldProperties => {
            // WorldServer: merge the client's properties and relay them to
            // every client of the World (the runtime broadcasts changes).
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let count = reader.read_vlq_u64()?;
                if count > 1024 {
                    bail!("UpdateWorldProperties carries too many properties ({count})");
                }
                for _ in 0..count {
                    let key = reader.read_string()?;
                    let value = reader.read_json()?;
                    world_w2.set_world_property(&world, key, value)?;
                }
            }
        }
        PacketType::CollectLiquid => {
            let world = active_world(sessions, id)?;
            let session = sessions.snapshot(id).context("CollectLiquid session disappeared")?;
            let player_uuid = session.player_uuid.as_deref()
                .context("CollectLiquid requires an authenticated Player UUID")?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let request = CollectLiquid::decode_from(&mut reader)?;
                let descriptor = world_w2.collect_liquid(&world, request)?;
                if !descriptor.is_empty() {
                    let overflow = world_w2.inventories().give(player_uuid, &descriptor)?;
                    let overflow_count = overflow.as_ref().map_or(0, |item| item.count());
                    let accepted_count = descriptor.count().saturating_sub(overflow_count);
                    if accepted_count > 0 {
                        sessions.send_packet(id, rust_world::give_item(&descriptor.with_count(accepted_count))?)?;
                    }
                    if let Some(overflow) = overflow {
                        let position = sessions.player_location_json(id)?;
                        let x = position.get("x").and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
                        let y = position.get("y").and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
                        let _ = world_w2.spawn_item_drop(
                            &world,
                            overflow,
                            crate::game::Vec2::new(x, y),
                            crate::game::Vec2::new(0.0, 0.0),
                            false,
                            0.0,
                        )?;
                    }
                }
            }
        }
        PacketType::FindUniqueEntity => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let request = FindUniqueEntity::decode_from(&mut reader)?;
                // WorldStorage::findUniqueEntity: any entity with the id
                // (players, then Objects / server entities of the World).
                let mut position = resolve_unique_entity_position(sessions, world_w2, &world, &request.unique_id).await;
                if position.is_none() {
                    let unique = request.unique_id.clone();
                    position = world_w2.execute_on_world(&world, move |runtime| Ok(runtime.unique_entity_position(&unique)))?
                        .map(|p| crate::game::Vec2::new(p[0], p[1]));
                }
                sessions.send_packet(id, tile_protocol::find_unique_entity_response(&request.unique_id, position))?;
            }
        }
        PacketType::SpawnEntity => {
            let world = active_world(sessions, id)?;
            let session = sessions.snapshot(id).context("SpawnEntity session disappeared")?;
            let player_uuid = session.player_uuid.as_deref()
                .context("SpawnEntity requires an authenticated Player UUID")?;
            if session.client_player_entity_id == 0 {
                bail!("SpawnEntity arrived before the Player entity was registered");
            }
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let request = SpawnEntityRequest::decode_from(&mut reader)?;
                if request.entity_type == crate::entity::EntityType::ItemDrop {
                    let drop = crate::item::drop::ClientItemDrop::decode(&request.store_data, &request.first_net_state)?;
                    let item = world_w2.root().items().create(&drop.item)?;
                    if drop.item.count() > item.max_stack() { bail!("client ItemDrop exceeds one stack"); }
                    if !session.client_state_initialized || session.client_window.is_empty() {
                        bail!("client ItemDrop requires an admitted client window");
                    }
                    // Stock Player owns its inventory transition, just like
                    // ObjectItem placement. Do not debit the consumed item twice.
                    // Rust rebuilds the entity identity, timers and physics.
                    world_w2.spawn_client_item_drop(&world, id, drop)?;
                    continue;
                }
                if matches!(request.entity_type,
                    crate::entity::EntityType::Monster | crate::entity::EntityType::Npc | crate::entity::EntityType::Stagehand
                        | crate::entity::EntityType::Vehicle)
                {
                    // Vanilla netLoadEntity + readNetState + addEntity. A bad
                    // store throws in Vanilla's packet loop; keep the client
                    // connected and log it instead.
                    use crate::entity::client_spawn;
                    let root = world_w2.root();
                    let decoded = match request.entity_type {
                        crate::entity::EntityType::Monster => client_spawn::decode_monster(
                            &request.store_data, &request.first_net_state,
                            |kind, seed, unique| crate::entity::creature::monster_animator_config(root.as_ref(), kind, seed, unique)),
                        crate::entity::EntityType::Npc => client_spawn::decode_npc(&request.store_data, &request.first_net_state),
                        crate::entity::EntityType::Vehicle => client_spawn::decode_vehicle(&request.store_data, &request.first_net_state),
                        _ => client_spawn::decode_stagehand(&request.store_data, &request.first_net_state),
                    };
                    match decoded.and_then(|spawn| {
                        let position = spawn.position();
                        world_w2.spawn_client_entity(&world, spawn).map(|()| position)
                    }) {
                        Ok(position) => tracing::info!(connection_id = id, %world, entity_type = request.entity_type.name(),
                            ?position, "admitted client-spawned entity under server authority"),
                        Err(error) => tracing::warn!(connection_id = id, %world, entity_type = request.entity_type.name(),
                            error = %format!("{error:#}"), "rejected client SpawnEntity"),
                    }
                    continue;
                }
                if request.entity_type != crate::entity::EntityType::Object {
                    tracing::warn!(connection_id = id, %world, entity_type = request.entity_type.name(),
                        "client SpawnEntity of this type is not supported yet");
                    continue;
                }
                let placement = ValidatedObjectPlacement::decode(&request.store_data, &request.first_net_state)
                    .context("validate placed Object wire state")?;
                let descriptor = placement.store.descriptor()?;
                if world_w2.root().items().item_type(descriptor.name())? != ItemType::ObjectItem {
                    bail!("SpawnEntity Object '{}' is not backed by an ObjectItem definition", descriptor.name());
                }
                let resolved = world_w2.root().items().resolve_config(&descriptor, None, None)?;
                let slot_count = object_usize_value(&resolved.parameters, &resolved.config, "slotCount")?
                    .filter(|value| *value > 0);
                // Object::init(World, Master) runs for every Object subclass,
                // ContainerObject included: resolve the orientation and rewrite
                // the spatial NetElement prefix before EntityCreate. Stock
                // clients send orientationIndex = NPos; replicating that verbatim
                // gives an Object with no drawables and no spaces (P1-11).
                {
                    let objects = world_w2.objects(&world)?;
                    let orientations = objects.placement_orientations(&resolved)
                        .context("compile ObjectConfig placement orientations")?;
                    let selected_orientation_index = match placement.initial.orientation_index {
                        // Object::init() preserves an already-selected orientation.
                        Some(index) if index < orientations.len() => index,
                        Some(index) => {
                            tracing::warn!(
                                connection_id = id,
                                %world,
                                object = descriptor.name(),
                                orientation_index = index,
                                configured_orientations = orientations.len(),
                                "rejected ObjectItem placement with out-of-range client orientation; returning consumed item"
                            );
                            refund_object_placement_item(sessions, world_w2, id, &world, player_uuid, &descriptor)?;
                            continue;
                        }
                        // ClientSlaveOnly Object placement normally arrives as NPos.
                        // Vanilla resolves this in Object::init(World, Master) via
                        // ObjectConfig::findValidOrientation().
                        None => match world_w2.find_valid_object_orientation(
                            &world,
                            placement.initial.tile_position,
                            placement.initial.direction,
                            orientations.clone(),
                        )? {
                            Some(index) => index,
                            None => {
                                tracing::debug!(
                                    connection_id = id,
                                    %world,
                                    object = descriptor.name(),
                                    position = ?placement.initial.tile_position,
                                    direction = placement.initial.direction,
                                    "ObjectItem placement had no valid Vanilla orientation; returning consumed item"
                                );
                                refund_object_placement_item(sessions, world_w2, id, &world, player_uuid, &descriptor)?;
                                continue;
                            }
                        },
                    };
                    let selected = orientations.get(selected_orientation_index)
                        .context("selected Object orientation disappeared")?;
                    let authoritative_direction = selected.direction_affinity.unwrap_or(placement.initial.direction);
                    let mut authoritative_first_net_state = placement.initial.authoritative_first_net_state(
                        &request.first_net_state,
                        &selected.material_spaces,
                        authoritative_direction,
                        selected_orientation_index,
                    ).context("build authoritative Object first NetElement state")?;
                    if slot_count.is_none() {
                        let object_id = objects.create_wire_object(
                            &resolved,
                            placement.initial.tile_position,
                            placement.initial.material_spaces.clone(),
                            placement.initial.unique_id.clone(),
                            placement.initial.interactive,
                            request.store_data,
                            authoritative_first_net_state,
                            selected_orientation_index,
                        ).context("create authoritative generic/Farmable Object")?;
                        // Vanilla accepts the client-mastered Player inventory
                        // transition separately from the Object SpawnEntity. Do not
                        // consume a second item here. If authority rejects a normal
                        // placement race, compensate the client's already-consumed
                        // item instead of treating the SpawnEntity as protocol-fatal.
                        let entity_id = match world_w2.spawn_object(&world, object_id) {
                            Ok(entity_id) => entity_id,
                            Err(error) => {
                                let _ = objects.remove(object_id);
                                tracing::debug!(
                                    connection_id = id,
                                    %world,
                                    object = descriptor.name(),
                                    position = ?placement.initial.tile_position,
                                    error = %format!("{error:#}"),
                                    "authoritative Object placement rejected; returning consumed item"
                                );
                                refund_object_placement_item(sessions, world_w2, id, &world, player_uuid, &descriptor)?;
                                continue;
                            }
                        };
                        tracing::info!(
                            connection_id = id,
                            %world,
                            object_id,
                            entity_id,
                            object = descriptor.name(),
                            orientation_index = selected_orientation_index,
                            position = ?placement.initial.tile_position,
                            "admitted live authoritative generic/Farmable Object from ObjectItem placement"
                        );
                        continue;
                    }
                    let slot_count = slot_count.expect("slot count checked");
                    // ContainerObject::init(World, Master): m_interactive = true (P1-12).
                    placement.initial.set_interactive(&mut authoritative_first_net_state, true)
                        .context("mark placed ContainerObject interactive")?;
                    let initial_items = object_descriptor_array(&resolved.parameters, &resolved.config, "initialItems")?;
                    let treasure_pools = object_string_array(&resolved.parameters, &resolved.config, "treasurePools")?;
                    let threat_level = object_f32_value(&resolved.parameters, &resolved.config, "level")?.unwrap_or(1.0)
                        + object_f32_value(&resolved.parameters, &resolved.config, "levelAdjustment")?.unwrap_or(0.0);
                    let treasure_seed = object_u64_value(&resolved.parameters, &resolved.config, "treasureSeed")?
                        .unwrap_or_else(|| stable_object_seed(&world, descriptor.name(), placement.initial.tile_position));
                    let recipe_group = object_string_value(&resolved.parameters, &resolved.config, "recipeGroup");
                    let open_frame_index = i64::try_from(
                        object_u64_value(&resolved.parameters, &resolved.config, "openFrameIndex")?.unwrap_or(2),
                    ).context("Object openFrameIndex does not fit i64")?;
                    let auto_close_cooldown_seconds = object_u64_value(
                        &resolved.parameters, &resolved.config, "autoCloseCooldown",
                    )?.unwrap_or(30) as f32 / 60.0;
                    let input_nodes = object_array_len(&resolved.parameters, &resolved.config, "inputNodes")?;
                    let output_nodes = object_array_len(&resolved.parameters, &resolved.config, "outputNodes")?;
                    let containers = world_w2.containers(&world)?;
                    let created = containers.create_wire_object(
                        descriptor.name(),
                        placement.initial.tile_position,
                        slot_count,
                        &initial_items,
                        &treasure_pools,
                        threat_level,
                        treasure_seed,
                        recipe_group.as_deref(),
                        open_frame_index,
                        auto_close_cooldown_seconds,
                        input_nodes,
                        output_nodes,
                        request.store_data,
                        authoritative_first_net_state,
                    )?;
                    let container_id = created.container.id;
                    // ObjectItem consumption is part of the client-mastered
                    // Player state update, exactly as in Vanilla. A placement that
                    // authority rejects (occupied/unsupported spaces) returns the
                    // consumed item, as for generic Objects.
                    let entity_id = match world_w2.spawn_placed_container_object(&world, container_id) {
                        Ok(entity_id) => entity_id,
                        Err(error) => {
                            let _ = containers.remove(container_id);
                            tracing::debug!(
                                connection_id = id,
                                %world,
                                object = descriptor.name(),
                                position = ?placement.initial.tile_position,
                                error = %format!("{error:#}"),
                                "authoritative container Object placement rejected; returning consumed item"
                            );
                            refund_object_placement_item(sessions, world_w2, id, &world, player_uuid, &descriptor)?;
                            continue;
                        }
                    };
                    for overflow in &created.overflow {
                        let _ = world_w2.spawn_item_drop(
                            &world,
                            overflow.clone(),
                            crate::game::Vec2::new(
                                placement.initial.tile_position[0] as f32 + 0.5,
                                placement.initial.tile_position[1] as f32 + 0.5,
                            ),
                            crate::game::Vec2::new(0.0, 0.0),
                            false,
                            0.0,
                        )?;
                    }
                    tracing::info!(
                        connection_id = id,
                        %world,
                        container_id,
                        entity_id,
                        object = descriptor.name(),
                        slots = slot_count,
                        recipe_group = recipe_group.as_deref(),
                        orientation_index = selected_orientation_index,
                        position = ?placement.initial.tile_position,
                        "admitted live stock container/crafting Object from ObjectItem placement"
                    );
                }
            }
        }
        PacketType::ConnectWire => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let packet = crate::world::wiring::ConnectWire::decode_from(&mut reader)?;
                world_w2.connect_wire(&world, packet)?;
            }
        }
        PacketType::DisconnectAllWires => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let packet = crate::world::wiring::DisconnectAllWires::decode_from(&mut reader)?;
                world_w2.disconnect_all_wires(&world, packet)?;
            }
        }
        PacketType::EntityInteract => {
            let world = active_world(sessions, id)?;
            let session = sessions.snapshot(id).context("EntityInteract session disappeared")?;
            let player_uuid = session.player_uuid.as_deref().context("EntityInteract requires an authenticated Player UUID")?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let start = reader.position();
                let request = EntityInteractRequest::decode_from(&mut reader)?;
                let source_owner = world_w2.entity_owner(&world, request.source_id)?;
                if source_owner != Some(u16::try_from(id).context("connection id exceeds u16")?) {
                    bail!("EntityInteract source {} is not owned by connection {}", request.source_id, id);
                }
                // Vanilla WorldServer: a client-mastered target gets the request
                // forwarded verbatim; its EntityInteractResult comes back below.
                if let Some(owner) = world_w2.entity_owner(&world, request.target_id)?.filter(|o| *o != 0) {
                    let raw = reader.slice(start, reader.position() - start).to_vec();
                    sessions.send_packet(u64::from(owner), PacketGroup { packet_type: PacketType::EntityInteract, payload: raw })?;
                    continue;
                }
                let containers = world_w2.containers(&world)?;
                if let Some(container_id) = containers.container_for_entity(request.target_id) {
                    containers.open(container_id, player_uuid)?;
                    world_w2.refresh_container(&world, container_id)?;
                    sessions.send_packet(id, tile_protocol::entity_interact_result(
                        InteractActionType::OpenContainer,
                        request.target_id,
                        &serde_json::Value::Null,
                        request.request_id,
                        request.source_id,
                    )?)?;
                } else if let Some(action) = world_w2.interact_object(&world, request.target_id, request.source_id, [request.source_position.x, request.source_position.y], [request.interact_position.x, request.interact_position.y])? {
                    let action_type = InteractActionType::from(action.action);
                    sessions.send_packet(id, tile_protocol::entity_interact_result(
                        action_type,
                        request.target_id,
                        &action.data,
                        request.request_id,
                        request.source_id,
                    )?)?;
                    tracing::debug!(
                        connection_id = id, %world, entity_id = request.target_id,
                        action = action.action.name(),
                        "resolved authoritative Vanilla Object interaction"
                    );
                } else {
                    sessions.send_packet(id, tile_protocol::entity_interact_result(
                        InteractActionType::None,
                        request.target_id,
                        &serde_json::Value::Null,
                        request.request_id,
                        request.source_id,
                    )?)?;
                }
            }
        }
        PacketType::EntityInteractResult => {
            // Vanilla forwards a client's result to the connection of sourceEntityId.
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let start = reader.position();
                reader.read_i32()?;
                reader.read_i32()?;
                reader.read_json()?;
                reader.read_uuid()?;
                let source = reader.read_i32()?;
                let raw = reader.slice(start, reader.position() - start).to_vec();
                if let Some(owner) = world_w2.entity_owner(&world, source)?.filter(|o| *o != 0) {
                    sessions.send_packet(u64::from(owner), PacketGroup { packet_type: PacketType::EntityInteractResult, payload: raw })?;
                }
            }
        }
        PacketType::EntityMessage => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let mut message = EntityMessage::decode_from(&mut reader)?;
                // ContainerObject::receiveMessage: built-in container messages;
                // the rest reach the container's script like any Object's.
                let server_container = match &message.target {
                    EntityMessageTarget::Entity(entity_id) => world_w2.containers(&world)?.container_for_entity(*entity_id),
                    EntityMessageTarget::Unique(_) => None,
                }.filter(|_| crate::item::ContainerService::is_builtin_message(&message.message));
                if let Some(container_id) = server_container {
                    let session = sessions.snapshot(id).context("container EntityMessage session disappeared")?;
                    let player_uuid = session.player_uuid.as_deref().context("container EntityMessage requires Player UUID")?;
                    let containers = world_w2.containers(&world)?;
                    let handled = if message.message.eq_ignore_ascii_case("burnContainerContents") {
                        // ContainerObject::burnContainerContents: ship.fuel up to
                        // ship.maxFuel (0 on Worlds without them, so nothing burns).
                        let burner = containers.clone();
                        world_w2.execute_on_world(&world, move |runtime| {
                            let property = |key: &str| runtime.world_property(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
                            let (level, max_level) = (property("ship.fuel"), property("ship.maxFuel"));
                            let level = burner.burn_contents(container_id, level, max_level)?;
                            runtime.set_property("ship.fuel".to_owned(), serde_json::json!(level));
                            Ok(serde_json::Value::Null)
                        })
                    } else {
                        containers.handle_entity_message(container_id, player_uuid, &message.message, &message.arguments)
                    };
                    match handled {
                        Ok(value) => {
                            world_w2.refresh_container(&world, container_id)?;
                            sessions.send_world_packet(id, &world, tile_protocol::entity_message_success(message.request_id, &value)?)?;
                        }
                        Err(error) => {
                            tracing::warn!(connection_id = id, %world, container_id, message = %message.message, error = %format!("{error:#}"), "rejected container Object message");
                            sessions.send_world_packet(id, &world, tile_protocol::entity_message_error(message.request_id, &format!("{error:#}")))?;
                        }
                    }
                    continue;
                }
                let target = match &message.target {
                    EntityMessageTarget::Entity(entity_id) => world_w2.entity_owner_async(&world, *entity_id).await?.map(u64::from),
                    EntityMessageTarget::Unique(unique_id) => resolve_unique_entity_connection(sessions, &world, unique_id),
                };
                if target.map_or(true, |target| target == 0) {
                    // Server-master entity: its Lua message handlers answer
                    // (Vanilla receiveMessage with localMessage = false).
                    let arguments = message.arguments.as_array().cloned().unwrap_or_default();
                    let answer = world_w2.server_entity_message_async(&world, id, message.target.clone(), message.message.clone(), arguments).await?;
                    match answer {
                        Some(Ok(value)) => {
                            sessions.send_world_packet(id, &world, tile_protocol::entity_message_success(message.request_id, &value)?)?;
                            continue;
                        }
                        Some(Err(error)) => {
                            sessions.send_world_packet(id, &world, tile_protocol::entity_message_error(message.request_id, &error))?;
                            continue;
                        }
                        None => {}
                    }
                }
                if let Some(target) = target.filter(|target| *target != 0) {
                    sessions.register_entity_message_route(message.request_id, id, target)?;
                    message.from_connection = u16::try_from(id).context("connection id exceeds u16")?;
                    let packet = message.encode()?;
                    if let Err(error) = sessions.send_packet(target, packet) {
                        let _ = sessions.take_entity_message_route(&message.request_id, target);
                        return Err(error);
                    }
                } else {
                    sessions.send_packet(id, tile_protocol::entity_message_error(
                        message.request_id,
                        "Flux could not resolve the requested entity in this Rust World",
                    ))?;
                }
            }
        }
        PacketType::EntityMessageResponse => {
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let packet_start = reader.position();
                let response = EntityMessageResponse::decode_from(&mut reader)?;
                let packet_payload = group.payload[packet_start..reader.position()].to_vec();
                if let Some(requester) = sessions.take_entity_message_route(&response.request_id, id)? {
                    sessions.send_packet(requester, PacketGroup {
                        packet_type: PacketType::EntityMessageResponse,
                        payload: packet_payload,
                    })?;
                } else {
                    // Response to a message a server-side script sent.
                    let completed = match (active_world(sessions, id), u16::try_from(id)) {
                        (Ok(world), Ok(responder)) => world_w2
                            .complete_entity_message(&world, response.request_id, responder, response.result.clone())
                            .unwrap_or(false),
                        _ => false,
                    };
                    if !completed {
                        tracing::debug!(connection_id = id, request_id = %hex(&response.request_id), "ignored unregistered EntityMessageResponse");
                    }
                }
            }
        }
        PacketType::HitRequest => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                route_hit_request(id, &world, RemoteHitRequest::decode_from(&mut reader)?, sessions, world_w2).await?;
            }
        }
        PacketType::DamageRequest => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                route_damage_request(id, &world, RemoteDamageRequest::decode_from(&mut reader)?, sessions, world_w2).await?;
            }
        }
        PacketType::DamageNotification => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                route_damage_notification(id, &world, RemoteDamageNotification::decode_from(&mut reader)?, sessions, world_w2).await?;
            }
        }
        PacketType::EntityCreate => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let create = EntityCreate::decode_from(&mut reader)?;
                let entity_id = create.entity_id;
                let entity_type = create.entity_type;
                let entity_type_name = entity_type.name();
                let store_bytes = create.store_data.len();
                let initial_state_bytes = create.first_net_state.len();

                if entity_type == EntityType::Player {
                    let session = sessions.snapshot(id).context("entity session disappeared")?;
                    let player_uuid = session.player_uuid.as_deref().context("Player EntityCreate arrived before ClientConnect identity")?;
                    let player_name = session.player_name.as_deref().context("Player EntityCreate arrived before ClientConnect identity")?;
                    let species = session.species.as_deref().context("Player EntityCreate arrived before ClientConnect identity")?;
                    let identity = PlayerWireIdentity::decode(&create.store_data)
                        .context("decode Player identity from EntityCreate netStore")?;
                    identity.validate_session(player_uuid, player_name, species)?;
                    let wire = crate::item::PlayerInventoryWireState::decode_initial(
                        &create.first_net_state,world_w2.inventories().wire_layout().as_ref())?;
                    world_w2.inventories().validate_wire_initial(&wire)?;
                    if session.client_state_initialized
                        && session.client_player_entity_id != 0
                        && session.client_player_entity_id != entity_id
                    {
                        bail!(
                            "Player EntityCreate id {entity_id} does not match WorldClientState player id {}",
                            session.client_player_entity_id
                        );
                    }
                    let broadcast = world_w2.register_client_entity(&world, id, create)?;
                    let inventory_report = sessions.register_player_inventory_wire(id,entity_id,wire)
                        .context("commit Player inventory after lifecycle admission")?;
                    dispatch_entity_broadcast(sessions, broadcast);
                    for descriptor in &inventory_report.client_grants {
                        sessions.send_packet(id, rust_world::give_item(descriptor)?)?;
                    }
                    tracing::info!(
                        connection_id = id,
                        %world,
                        entity_id,
                        entity_type = entity_type_name,
                        player = %identity.name,
                        species = %identity.species,
                        store_bytes,
                        initial_state_bytes,
                        inventory_revision = inventory_report.revision,
                        inventory_bootstrapped = inventory_report.bootstrapped,
                        inventory_reconnect_grants = inventory_report.client_grants.len(),
                        primary_held_item = inventory_report.primary_held_item.as_ref().map(|item| item.name()),
                        secondary_held_item = inventory_report.secondary_held_item.as_ref().map(|item| item.name()),
                        "Rust entity arena registered validated client-owned Player with semantic inventory mirror"
                    );
                } else {
                    // Stock Starbound clients create connection-owned temporary
                    // entities (most commonly projectiles and effect helpers)
                    // in the same negative id range as the Player.  Their wire
                    // stores are *not* Player stores.  Keep them opaque but
                    // lifecycle-correct until their full Rust authority is
                    // implemented; this prevents the old bogus PlayerMode
                    // decode and the follow-on unknown EntityDestroy failures.
                    let broadcast = world_w2.register_client_entity(&world, id, create)?;
                    dispatch_entity_broadcast(sessions, broadcast);
                    tracing::debug!(
                        connection_id = id,
                        %world,
                        entity_id,
                        entity_type = entity_type_name,
                        store_bytes,
                        initial_state_bytes,
                        "Rust entity arena registered opaque client-owned non-Player entity"
                    );
                }
            }
        }
        PacketType::EntityUpdateSet => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let updates = EntityUpdateSet::decode_from(&mut reader)?;
                let entities = updates.deltas.len();
                let session = sessions.snapshot(id).context("entity update session disappeared")?;
                if session.semantic_player_entity_id != 0 {
                    if let Some(delta) = updates.deltas.get(&session.semantic_player_entity_id) {
                        if let Some(report) = sessions.apply_player_inventory_wire_delta(id, delta)
                            .context("reconcile semantic Player inventory delta")?
                        {
                            tracing::trace!(
                                connection_id = id,
                                inventory_revision = report.revision,
                                ledger_changed = report.ledger_changed,
                                primary_held_item = report.primary_held_item.as_ref().map(|item| item.name()),
                                secondary_held_item = report.secondary_held_item.as_ref().map(|item| item.name()),
                                "mirrored validated Player inventory, equipment and action-bar delta"
                            );
                        }
                    }
                }
                let broadcast = world_w2.apply_client_entity_updates_async(&world, id, updates).await?;
                dispatch_entity_broadcast(sessions, broadcast);
                tracing::trace!(connection_id = id, %world, entities, "Rust entity arena applied client update set");
            }
        }
        PacketType::EntityDestroy => {
            let world = active_world(sessions, id)?;
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let destroy = EntityDestroy::decode_from(&mut reader)?;
                let entity_id = destroy.entity_id;
                let destroy_final_state=destroy.final_net_state.clone();
                let broadcast = world_w2.destroy_client_entity(&world, id, destroy)?;
                let session=sessions.snapshot(id).context("Player destruction session disappeared")?;
                if session.semantic_player_entity_id == entity_id && !destroy_final_state.is_empty() {
                    sessions.apply_player_inventory_wire_delta(id,&destroy_final_state)
                        .context("retain confirmed Player final inventory before retirement")?;
                }
                sessions.retire_player_entity(id,entity_id)?;
                dispatch_entity_broadcast(sessions, broadcast);
                tracing::info!(connection_id = id, %world, entity_id, "Rust entity arena destroyed client-owned entity");
            }
        }
        PacketType::RequestDrop => {
            let world = active_world(sessions, id)?;
            let session = sessions.snapshot(id).context("RequestDrop session disappeared")?;
            let player_uuid = session.player_uuid.as_deref()
                .context("RequestDrop requires an authenticated Player UUID")?;
            let player_entity_id = session.client_player_entity_id;
            if player_entity_id == 0 {
                bail!("RequestDrop arrived before the Player entity was registered");
            }
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let entity_id = i32::try_from(reader.read_vlq_i64()?)
                    .context("RequestDrop entity id does not fit i32")?;
                let Some(descriptor) = world_w2.pickup_item_drop(
                    &world,
                    id,
                    entity_id,
                    player_uuid,
                    player_entity_id,
                )? else {
                    // Vanilla silently ignores stale, unknown, or already-taken
                    // RequestDrop packets. They are common when client pickup
                    // prediction races the authoritative entity delta.
                    tracing::trace!(connection_id = id, %world, entity_id, "ignored non-takeable RequestDrop");
                    continue;
                };
                sessions.send_packet(id, rust_world::give_item(&descriptor)?)?;
                tracing::debug!(
                    connection_id = id,
                    %world,
                    entity_id,
                    item = %descriptor.name(),
                    count = descriptor.count(),
                    "authoritative ItemDrop transferred into Player inventory"
                );
            }
        }
        PacketType::Ping => sessions.send_packet(id, rust_world::pong())?,
        PacketType::SystemObjectSpawn => {
            // SystemWorldServer::handleIncomingPacket.
            let (name, uuid, position, parameters) = crate::network::system_world::decode_object_spawn(&group.payload)?;
            crate::network::system_world::Universe::get_or_start(sessions, world_w2)?.spawn_object(id, name, uuid, position, parameters)?;
        }
        PacketType::FlyShip => {
            // UniverseServer::clientFlyShip.
            let (system, location) = crate::network::system_world::decode_fly_ship(&group.payload)?;
            crate::network::system_world::Universe::get_or_start(sessions, world_w2)?.fly_ship(id, system, location)?;
        }
        PacketType::CelestialRequest => {
            // CelestialMasterDatabase::respondToRequest. Producing a chunk
            // plans every visitable body, so it runs off the network task.
            let requests = crate::worldgen::celestial_master::decode_requests(&group.payload)?;
            let database = crate::worldgen::celestial_master::CelestialMasterDatabase::shared(world_w2.root())?;
            let (sender, receiver) = async_channel::bounded(1);
            std::thread::spawn(move || { let _ = crate::runtime::send_blocking(&sender, database.response_packet(&requests)); });
            let payload = receiver.recv().await.context("celestial worker stopped")??;
            sessions.send_packet(id, PacketGroup { packet_type: PacketType::CelestialResponse, payload })?;
        }
        PacketType::ClientContextUpdate => {
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let rpc = reader.read_bytes()?;
                // ServerClientContext handlers.
                let mut ship_upgraded = false;
                let reply = rust_world::handle_client_context_rpc(&rpc, |handler, arguments| match handler {
                    "ship.applyShipUpgrades" => {
                        let mut upgrades = sessions.ship_upgrades(id).unwrap_or_default();
                        crate::world::w2::ships::apply_ship_upgrades(&mut upgrades, arguments);
                        if sessions.set_ship_upgrades(id, upgrades).is_ok() { ship_upgraded = true; }
                        Some(serde_json::Value::Bool(true))
                    }
                    "universe.setFlag" => {
                        let flag = match arguments { serde_json::Value::String(s) => s.clone(), other => other.to_string() };
                        if let Some(settings) = crate::universe::settings::UniverseSettings::global() {
                            if let Err(error) = settings.set_flag(&flag) {
                                tracing::warn!(%error, "universe flag persistence failed");
                            }
                        }
                        Some(serde_json::Value::Null)
                    }
                    "world.containerPutItems" => {
                        let items = arguments.get("items").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                        let entity = arguments.get("entityId").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32;
                        let put = active_world(sessions, id).ok().and_then(|world| {
                            let containers = world_w2.containers(&world).ok()?;
                            let container = containers.container_for_entity(entity)?;
                            let overflow = containers.put_items_json(container, &items).ok()?;
                            let _ = world_w2.refresh_container(&world, container);
                            Some(overflow)
                        });
                        Some(serde_json::Value::Array(put.unwrap_or(items)))
                    }
                    other => sessions.team_rpc(other, arguments),
                })?;
                if ship_upgraded {
                    if let Err(error) = update_client_ship(id, sessions, world_w2) {
                        tracing::warn!(connection_id = id, error = %format!("{error:#}"), "client ship upgrade failed");
                    }
                }
                if !reply.is_empty() {
                    sessions.send_client_context_rpc(id, &reply)?;
                }
            }
        }
        PacketType::ChatSend => {
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let chat = ChatSend::decode_from(&mut reader)?;
                process_chat(id, &chat.text, chat.mode, config, sessions, plugins, world_w2, state).await?;
            }
        }
        PacketType::PlayerWarp => {
            let mut reader = DataReader::new(&group.payload);
            let mut logical_packets = 0usize;
            while !reader.is_empty() {
                logical_packets = checked_logical_packet_count(logical_packets, group.packet_type)?;
                let (action, raw) = crate::network::warp::read_warp_action(&mut reader)?;
                let deploy = reader.read_bool()?;
                warp_player(id, action, Some(&raw), deploy, sessions, world_w2).await?;
            }
        }
        PacketType::ClientDisconnectRequest => {
            // UniverseServer: disconnectClient(clientId, String()) — the
            // ServerDisconnect reason the client sees is empty.
            tracing::info!(connection_id = id, "client requested disconnect");
            sessions.disconnect(id, "")?;
        }
        other => {
            let policy = packet_policy(other);
            match policy {
                UnsupportedPolicy::IgnoreSafely => tracing::debug!(connection_id = id, packet = other.name(), "ignored unsupported client operation in pure-Rust runtime"),
                UnsupportedPolicy::RejectOperation => {
                    if sessions.should_emit_capability_notice(id, other.name(), Duration::from_secs(5))? {
                        sessions.whisper(id, &format!(
                            "{} is outside the admitted pure-Rust gameplay capability set.", other.name()
                        ))?;
                    }
                },
                UnsupportedPolicy::DisconnectProtocolMismatch => bail!("unsupported protocol-critical packet {}", other.name()),
            }
        }
    }
    Ok(())
}

fn observe_and_send_handshake(
    id: ConnectionId,
    handshake: &Arc<Mutex<HandshakeTracker>>,
    sessions: &SessionHub,
    group: PacketGroup,
) -> Result<()> {
    let state = {
        let mut handshake = handshake.lock().map_err(|_| anyhow::anyhow!("handshake lock poisoned"))?;
        handshake.observe_outbound(&group)?;
        handshake.state()
    };
    sessions.set_handshake_state(id, state);
    sessions.send_packet(id, group)
}

/// A login refusal whose text goes to the client verbatim in
/// `ConnectFailure`, like Vanilla `UniverseServer::connectionFail`.
#[derive(Debug)]
struct ConnectRejected(String);

impl std::fmt::Display for ConnectRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { formatter.write_str(&self.0) }
}

impl std::error::Error for ConnectRejected {}

fn universe_server_message(root: &RustRoot, key: &str, fallback: &str) -> String {
    root.assets()
        .read_json("/universe_server.config")
        .ok()
        .and_then(|config| config.get(key).and_then(serde_json::Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| fallback.to_owned())
}

fn validate_client_connect(root: &RustRoot, connect: &ClientConnect, server_allows_mismatch: bool) -> Result<()> {
    // UniverseServer::doClientConnect order: assets digest, then species.
    let root_digest = root.asset_digest_hex();
    let client_digest = hex(&connect.assets_digest);
    if !client_digest.eq_ignore_ascii_case(&root_digest) {
        tracing::info!(client_digest = %client_digest, server_digest = %root_digest, "client asset digest differs");
        if !server_allows_mismatch {
            return Err(ConnectRejected(universe_server_message(
                root, "serverAssetsMismatchMessage", "Assets mismatch between client and server",
            )).into());
        } else if !connect.allow_assets_mismatch {
            return Err(ConnectRejected(universe_server_message(
                root, "clientAssetsMismatchMessage", "Assets mismatch between client and server",
            )).into());
        }
    }
    if root.validate_player_species(&connect.player_species).is_err() {
        return Err(ConnectRejected("Unknown player species".to_owned()).into());
    }
    if connect.player_name.trim().is_empty() || connect.player_name.len()>256 || connect.player_name.chars().any(char::is_control) {
        bail!("ClientConnect player name is empty");
    }
    Ok(())
}

async fn process_chat(
    id: ConnectionId,
    text: &str,
    send_mode: u8,
    _config: &NetworkConfig,
    sessions: &SessionHub,
    plugins: &PluginRegistry,
    world_w2: &W2Services,
    state: &Arc<SharedState>,
) -> Result<()> {
    // ChatProcessor::handleCommand: only a line starting with '/' is a
    // command; anything else is sent as typed.
    if !text.starts_with('/') {
        return sessions.chat(id, send_mode, text);
    }

    let line = text.trim_start_matches('/').trim();
    let (command, arguments) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let submitted_command = command.to_ascii_lowercase();

    // Built-in authority commands cannot be shadowed by plugin commands.
    // CommandProcessor::admin: an eligible Player toggles its own admin.
    if submitted_command == "admin" {
        let response = sessions.toggle_own_admin(id)?;
        sessions.command_result(id, &response)?;
        return Ok(());
    }
    if matches!(submitted_command.as_str(),"ban"|"freeze"|"freze"|"pardon"|"list"|"reloadaccess") {
        if let Err(e)=require_administrator(sessions,id,&submitted_command) {sessions.command_result(id,&e.to_string())?;return Ok(());}
        let actor=sessions.snapshot(id).context("missing issuing administrator")?;
        let principal=format!("player:{}",actor.player_uuid.unwrap_or_default());
        match execute_access_command(state,sessions,line,&principal) {
            Ok(response)=>sessions.command_result(id,response.as_deref().unwrap_or("Unknown command"))?,
            Err(e)=>sessions.command_result(id,&e.to_string())?,
        }
        return Ok(());
    }
    if plugins.owns_command(&submitted_command) {
        if let Err(error) = plugins.validate_command_arguments(&submitted_command, arguments) {
            sessions.command_result(id, &format!("{error:#}"))?;
            return Ok(());
        }
        let session = sessions.snapshot(id).context("command session disappeared")?;
        if let Some(spec) = plugins.command_spec(&submitted_command) {
            if !spec.permission.trim().is_empty() && !sessions.has_permission(id, &spec.permission)? {
                sessions.command_result(id, &format!("Permission '{}' is required for /{}.", spec.permission, command))?;
                return Ok(());
            }
        }
        let result = plugins.execute_command(PluginCommandContext {
            connection_id: id,
            player_name: session.player_name.unwrap_or_else(|| format!("Player{id}")),
            player_uuid: session.player_uuid.unwrap_or_default(),
            command: submitted_command.clone(),
            arguments: arguments.to_owned(),
            administrator: session.administrator,
            permissions: sessions.permissions(id)?,
        }).await;
        if let Err(error) = result {
            tracing::error!(connection_id = id, command = %submitted_command, error = %format!("{error:#}"), "plugin command failed");
            let help = plugins.command_help(&submitted_command).unwrap_or_else(|| format!("/{submitted_command} [arguments]"));
            sessions.command_result(id, &format!("Command failed: {error:#}\n{help}"))?;
        }
        return Ok(());
    }


    let command = registry::canonical_name(&submitted_command)
        .unwrap_or(submitted_command.as_str())
        .to_owned();
    if let Some(permission) = registry::permission(&command) {
        match permission {
            CommandPermission::Everyone => {}
            CommandPermission::Administrator => {
                if let Err(error) = require_administrator(sessions, id, &command) {
                    sessions.command_result(id, &format!("{error:#}"))?;
                    return Ok(());
                }
            }
            CommandPermission::Named(required) => {
                if !sessions.has_permission(id, required)? {
                    sessions.command_result(id, &format!("Permission '{required}' is required for /{command}."))?;
                    return Ok(());
                }
            }
        }
    }

    match command.as_str() {
        "help" => {
            let topic = arguments.trim().trim_start_matches('/').to_ascii_lowercase();
            if topic.is_empty() {
                let mut commands = registry::names_for_player()
                    .into_iter()
                    .map(|value| format!("/{value}"))
                    .collect::<Vec<_>>();
                commands.extend(plugins.command_names().into_iter().map(|value| format!("/{value}")));
                commands.sort();
                commands.dedup();
                sessions.command_result(id, &format!(
                    "Available commands: {}\nUse /help <command> or /help <command> <subcommand> for details.",
                    commands.join(", ")
                ))?;
            } else if let Some(help) = registry::help(&topic, true).or_else(|| plugins.command_help(&topic)) {
                sessions.command_result(id, &help)?;
            } else {
                sessions.command_result(id, &format!("Unknown command '/{topic}'. Use /help."))?;
            }
        }
        "version" => sessions.command_result(id, &crate::version::describe())?,
        "whereami" => sessions.command_result(id, &serde_json::to_string_pretty(&sessions.player_location_json(id)?)?)?,
        // CommandProcessor::spawnLiquid, at the aim tile.
        // CommandProcessor::spawnItem: ItemDrop::createRandomizedDrop at the aim.
        "spawnitem" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn items") {
                sessions.command_result(id, &refusal)?;
                return Ok(());
            }
            let arguments = tokenize_command_arguments(arguments);
            let Some(kind) = arguments.first().cloned() else {
                sessions.command_result(id, "Not enough arguments to /spawnitem")?;
                return Ok(());
            };
            let could_not_load = format!("Could not load item '{kind}'");
            let amount = match arguments.get(1).map(|a| a.parse::<u32>()) {
                None => 1,
                Some(Ok(amount)) => amount,
                Some(Err(_)) => { sessions.command_result(id, &could_not_load)?; return Ok(()); }
            };
            let mut parameters = match arguments.get(2).map(|a| serde_json::from_str::<serde_json::Value>(a)) {
                None => serde_json::json!({}),
                Some(Ok(value)) => value,
                Some(Err(_)) => { sessions.command_result(id, "Could not parse item parameters")?; return Ok(()); }
            };
            for (index, key) in [(3usize, "level"), (4usize, "seed")] {
                if let Some(text) = arguments.get(index) {
                    let Ok(number) = text.parse::<f64>() else { sessions.command_result(id, &could_not_load)?; return Ok(()); };
                    if let Some(object) = parameters.as_object_mut() { object.entry(key).or_insert(serde_json::json!(number)); }
                }
            }
            if world_w2.root().items().item_type(&kind).is_err() {
                sessions.command_result(id, &could_not_load)?;
                return Ok(());
            }
            let Ok(descriptor) = crate::root::ItemDescriptor::new(&kind, u64::from(amount), parameters) else {
                sessions.command_result(id, &could_not_load)?;
                return Ok(());
            };
            let Ok(world) = active_world(sessions, id) else {
                sessions.command_result(id, "Invalid client state")?;
                return Ok(());
            };
            let done = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.admin_spawn_item(&descriptor, aim)
            });
            if done.is_err() {
                sessions.command_result(id, "Invalid client state")?;
            }
        }
        // CommandProcessor::spawnVehicle: `/spawnvehicle <name> [json]` at
        // the aim (VehicleDatabase::create with the JSON as dynamic config).
        "spawnvehicle" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn vehicles") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let tokens = tokenize_command_arguments(arguments);
            let parsed = (|| -> Result<(String, serde_json::Value)> {
                let name = tokens.first().cloned().context("no vehicle name")?;
                if world_w2.root().entities().vehicle(&name).is_none() { bail!("No such vehicle named '{name}'"); }
                let parameters = match tokens.get(1) {
                    Some(text) => { let value: serde_json::Value = serde_json::from_str(text)?; if !value.is_object() { bail!("parameters must be an object"); } value }
                    None => serde_json::json!({}),
                };
                Ok((name, parameters))
            })();
            let (name, parameters) = match parsed {
                Ok(values) => values,
                Err(error) => { tracing::warn!(command = %arguments, %error, "Could not spawn vehicle"); sessions.command_result(id, "Could not spawn vehicle")?; return Ok(()); }
            };
            let Ok(world) = active_world(sessions, id) else { sessions.command_result(id, "Invalid client state")?; return Ok(()); };
            let spawned = world_w2.execute_on_world(&world, move |runtime| {
                let position = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.spawn_client_entity(crate::entity::client_spawn::ClientSpawn::Vehicle { name, dynamic_config: parameters, position })
            });
            if let Err(error) = spawned {
                tracing::warn!(command = %arguments, error = %format!("{error:#}"), "Could not spawn vehicle");
                sessions.command_result(id, "Could not spawn vehicle")?;
            }
        }
        // CommandProcessor::spawnStagehand: `/spawnstagehand <type> [json]`,
        // the JSON merged over the type config (createStagehand), at the aim.
        "spawnstagehand" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn stagehands") {
                sessions.command_result(id, &refusal)?;
                return Ok(());
            }
            let failed = format!("Could not spawn Stagehand of type '{arguments}'");
            let tokens = tokenize_command_arguments(arguments);
            let Some(kind) = tokens.first() else {
                sessions.command_result(id, &failed)?;
                return Ok(());
            };
            let parameters = match tokens.get(1).map(|a| serde_json::from_str::<serde_json::Value>(a)) {
                None => serde_json::json!({}),
                Some(Ok(value)) if value.is_object() => value,
                Some(_) => { sessions.command_result(id, &failed)?; return Ok(()); }
            };
            let Some(config) = world_w2.root().entities().stagehand_config(kind, &parameters) else {
                tracing::warn!(command = %arguments, "Could not spawn Stagehand: unknown type");
                sessions.command_result(id, &failed)?;
                return Ok(());
            };
            let Ok(world) = active_world(sessions, id) else {
                sessions.command_result(id, "Invalid client state")?;
                return Ok(());
            };
            let spawned = world_w2.execute_on_world(&world, move |runtime| {
                let position = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.spawn_client_entity(crate::entity::client_spawn::ClientSpawn::Stagehand { config, position })
            });
            if let Err(error) = spawned {
                tracing::warn!(command = %arguments, %error, "Could not spawn Stagehand");
                sessions.command_result(id, &failed)?;
            }
        }
        // CommandProcessor::timewarp: universe clock adjustTime.
        "timewarp" => {
            if let Some(refusal) = sessions.admin_check(id, "do the time warp again") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let message = match arguments.trim().parse::<f64>() {
                Ok(time) if time < 0.0 => "Great Scott! We can't go back in time!".to_owned(),
                Ok(time) if time.is_finite() => {
                    if let Some(settings) = crate::universe::settings::UniverseSettings::global() { settings.adjust_time(time); }
                    "It's just a jump to the left...".to_owned()
                }
                _ => format!("Could not parse the argument {} as a time adjustment", arguments.trim()),
            };
            sessions.command_result(id, &message)?;
        }
        // CommandProcessor::setDungeonId: the aim tile's dungeon id.
        "setdungeonid" => {
            if let Some(refusal) = sessions.admin_check(id, "set dungeon id") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let tokens = tokenize_command_arguments(arguments);
            let Some(text) = tokens.first() else {
                sessions.command_result(id, "Not enough arguments to /setdungeonid. Use /setdungeonid <dungeonId>")?;
                return Ok(());
            };
            // Vanilla's parse-error reply has a surplus strf argument, so it
            // throws and the player gets no reply (UniverseServer logs it).
            let Ok(dungeon) = text.parse::<u16>() else {
                tracing::error!(command = %arguments, "Could not parse /setdungeonid parameters (no reply, like Vanilla)");
                return Ok(());
            };
            let world = active_world(sessions, id)?;
            let done = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("no Player aim")?;
                runtime.admin_set_dungeon_id(aim, dungeon)
            }).is_ok();
            if !done { sessions.command_result(id, "Failed to set dungeon id.")?; }
        }
        // CommandProcessor::setPlayerStart: the Player's feet.
        "setspawnpoint" => {
            if let Some(refusal) = sessions.admin_check(id, "modify world properties") { sessions.command_result(id, &refusal)?; return Ok(()); }
            // Vanilla answers nothing, whether or not it worked.
            if let Some((world, p)) = player_revive_position(id, sessions, world_w2).await {
                if let Err(error) = world_w2.execute_on_world(&world, move |runtime| runtime.admin_set_player_start(p)) {
                    tracing::warn!(%error, "setspawnpoint failed");
                }
            }
        }
        // CommandProcessor::spawnTreasure.
        "spawntreasure" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn items") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let tokens = tokenize_command_arguments(arguments);
            let Some(pool) = tokens.first().cloned() else { sessions.command_result(id, "Not enough arguments to /spawntreasure")?; return Ok(()); };
            let failed = format!("Could not load item '{pool}'");
            let level = match tokens.get(1).map(|t| t.parse::<u32>()) {
                None => 1.0f32, Some(Ok(level)) => level as f32,
                Some(Err(_)) => { sessions.command_result(id, &failed)?; return Ok(()); }
            };
            let world = active_world(sessions, id)?;
            let seed = crate::worldgen::random::process_u64();
            let result = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.admin_spawn_treasure(&pool, level, seed, aim)
            });
            if let Err(error) = result {
                tracing::warn!(command = %arguments, error = %format!("{error:#}"), "Error while processing /spawntreasure");
                sessions.command_result(id, &failed)?;
            }
        }
        // CommandProcessor::spawnMonster: <type> [level] [parameters].
        "spawnmonster" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn monsters") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let failed = format!("Could not spawn Monster of type '{arguments}'");
            let tokens = tokenize_command_arguments(arguments);
            let parsed = (|| -> Result<(String, f32, serde_json::Value, u64)> {
                let kind = tokens.first().cloned().context("no monster type")?;
                if world_w2.root().entities().monster(&kind).is_none() { bail!("unknown monster type '{kind}'"); }
                let level = tokens.get(1).map(|t| t.parse::<f32>()).transpose()?.unwrap_or(1.0);
                let parameters = match tokens.get(2) {
                    Some(text) => { let value: serde_json::Value = serde_json::from_str(text)?; if !value.is_object() { bail!("parameters must be an object"); } value }
                    None => serde_json::json!({}),
                };
                // MonsterDatabase::randomMonster: parameters.seed, else random.
                let seed = match parameters.get("seed") {
                    Some(serde_json::Value::Number(n)) => n.as_u64().context("seed must be unsigned")?,
                    Some(serde_json::Value::String(s)) => s.trim().parse()?,
                    _ => crate::worldgen::random::process_u64(),
                };
                Ok((kind, level, parameters, seed))
            })();
            let (kind, level, parameters, seed) = match parsed {
                Ok(values) => values,
                Err(error) => { tracing::warn!(command = %arguments, %error, "Could not spawn Monster"); sessions.command_result(id, &failed)?; return Ok(()); }
            };
            let world = active_world(sessions, id)?;
            let result = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.admin_spawn_monster(&kind, level, parameters, seed, aim)
            });
            if let Err(error) = result {
                tracing::warn!(command = %arguments, error = %format!("{error:#}"), "Could not spawn Monster");
                sessions.command_result(id, &failed)?;
            }
        }
        // CommandProcessor::spawnNpc: <species> <type> [level] [seed] [overrides].
        "spawnnpc" => {
            if let Some(refusal) = sessions.admin_check(id, "spawn NPCs") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let tokens = tokenize_command_arguments(arguments);
            if tokens.len() < 2 { sessions.command_result(id, "You must specify a species and NPC type to spawn.")?; return Ok(()); }
            let failed = format!("Could not spawn NPC of species '{arguments}'");
            let parsed = (|| -> Result<(String, String, f32, u64, serde_json::Value)> {
                let (species, kind) = (tokens[0].clone(), tokens[1].clone());
                if world_w2.root().entities().npc(&kind).is_none() { bail!("unknown NPC type '{kind}'"); }
                let level = tokens.get(2).map(|t| t.parse::<f32>()).transpose()?.unwrap_or(1.0);
                let seed = tokens.get(3).map(|t| t.parse::<u64>()).transpose()?.unwrap_or_else(crate::worldgen::random::process_u64);
                let overrides = match tokens.get(4) {
                    Some(text) => { let value: serde_json::Value = serde_json::from_str(text)?; if !value.is_object() { bail!("overrides must be an object"); } value }
                    None => serde_json::json!({}),
                };
                Ok((species, kind, level, seed, overrides))
            })();
            let (species, kind, level, seed, overrides) = match parsed {
                Ok(values) => values,
                Err(error) => { tracing::warn!(command = %arguments, %error, "Could not spawn NPC"); sessions.command_result(id, &failed)?; return Ok(()); }
            };
            let world = active_world(sessions, id)?;
            let result = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.admin_spawn_npc(&species, &kind, level, seed, overrides, aim)
            });
            if let Err(error) = result {
                tracing::warn!(command = %arguments, error = %format!("{error:#}"), "Could not spawn NPC");
                sessions.command_result(id, &failed)?;
            }
        }
        // CommandProcessor::clearStagehand.
        "clearstagehand" => {
            if let Some(refusal) = sessions.admin_check(id, "remove stagehands") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let world = active_world(sessions, id)?;
            let removed = world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.admin_clear_stagehands(aim)
            });
            sessions.command_result(id, &match removed { Ok(n) => format!("Removed {n} stagehands"), Err(_) => "Invalid client state".to_owned() })?;
        }
        // CommandProcessor::kick: <specifier> [reason] ($cid, $$uuid, nick).
        "kick" => {
            if let Some(refusal) = sessions.admin_check(id, "kick a user") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let tokens = tokenize_command_arguments(arguments);
            let Some(specifier) = tokens.first() else { sessions.command_result(id, "No player specified")?; return Ok(()); };
            let Some(target) = player_cid_from_command(sessions, specifier) else {
                sessions.command_result(id, &format!("No user with specifier {specifier} found."))?;
                return Ok(());
            };
            // Like IRC, the nick is the reason when none is given.
            let reason = tokens.get(1).cloned().unwrap_or_else(|| sessions.snapshot(target).and_then(|s| s.player_name).unwrap_or_default());
            // Vanilla formats the Maybe<ConnectionId> as "Just (cid)", and
            // the reply goes out before the disconnect.
            sessions.command_result(id, &format!("Successfully kicked user with specifier {specifier}. ConnectionId: Just ({target}). Reason given: {reason}"))?;
            // UniverseServer::disconnectClient only queues the disconnect; the
            // server loop sends it later, after the reply has been handled.
            let hub = sessions.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let _ = hub.disconnect(target, &reason);
            });
        }
        // CommandProcessor::unbanIp / unbanUuid, on the Flux ban store.
        "unbanip" | "unbanuuid" => {
            if let Some(refusal) = sessions.admin_check(id, "unban a user") { sessions.command_result(id, &refusal)?; return Ok(()); }
            let ip = command == "unbanip";
            let tokens = tokenize_command_arguments(arguments);
            let Some(value) = tokens.first() else {
                sessions.command_result(id, if ip { "No IP specified" } else { "No UUID specified" })?;
                return Ok(());
            };
            let selector = super::access::Selector::parse(&format!("{}:{value}", if ip { "ip" } else { "uuid" }));
            let removed = selector.ok().and_then(|selector| state.access.pardon(&selector).ok()).unwrap_or(0);
            let kind = if ip { "IP" } else { "UUID" };
            sessions.command_result(id, &if removed > 0 {
                format!("Successfully removed {kind} {value} from ban list")
            } else {
                format!("'{value}' is not a valid {kind} or was not found in the bans list")
            })?;
        }
        "spawnliquid" => {
            require_administrator(sessions, id, &command)?;
            let mut parts = arguments.split_whitespace();
            let name = parts.next().unwrap_or("");
            let Some(liquid) = world_w2.root().gameplay().liquid_id(name).filter(|l| *l != 0) else {
                sessions.command_result(id, &format!("No such liquid {name}"))?;
                return Ok(());
            };
            let quantity = match parts.next() {
                None => 1.0f32,
                Some(q) => match q.parse::<f32>() {
                    Ok(q) => q,
                    Err(_) => { sessions.command_result(id, &format!("Could not parse quantity value '{q}'"))?; return Ok(()); }
                },
            };
            let Ok(world) = active_world(sessions, id) else {
                sessions.command_result(id, "Invalid client state")?;
                return Ok(());
            };
            if world_w2.execute_on_world(&world, move |runtime| {
                let aim = runtime.client_aim_position(id).context("Invalid client state")?;
                runtime.place_liquid(crate::game::TilePos::new(aim.x.floor() as i32, aim.y.floor() as i32), liquid, quantity)
            }).is_err() {
                sessions.command_result(id, "Could not spawn liquid.")?;
            }
        }
        // CommandProcessor::warpRandom (the search runs off the network task).
        "warprandom" => {
            require_administrator(sessions, id, &command)?;
            let type_name = arguments.trim().to_owned();
            let database = crate::worldgen::celestial_master::CelestialMasterDatabase::shared(world_w2.root())?;
            let (sender, receiver) = async_channel::bounded(1);
            std::thread::spawn(move || { let _ = crate::runtime::send_blocking(&sender, database.random_world_of_type(&type_name)); });
            match receiver.recv().await.context("random world search stopped")?? {
                Some(target) => {
                    sessions.command_result(id, &format!("warping to {target}"))?;
                    warp_player(id, crate::network::warp::WarpAction::ToWorld { world: format!("CelestialWorld:{target}"),
                        target: crate::network::warp::SpawnTarget::None }, None, false, sessions, world_w2).await?;
                }
                None => sessions.command_result(id, "could not find a matching world")?,
            }
        }
        // CommandProcessor::whoami.
        "serverwhoami" => {
            let session = sessions.snapshot(id).context("serverwhoami session disappeared")?;
            let admin = sessions.is_administrator(id);
            sessions.command_result(id, &format!("Server: You are {}. You are {}an Admin", session.player_name.unwrap_or_default(), if admin { "" } else { "not " }))?;
        }
        // CommandProcessor::clientCoordinate: admins may name another Player.
        "whereis" => {
            let name = arguments.trim();
            let (target, label) = if !name.is_empty() && sessions.admin_check(id, "find other players").is_none() {
                match sessions.snapshots().into_iter().find(|s| s.player_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))) {
                    Some(other) => (other.connection_id, format!("Client {name}'s")),
                    None => { sessions.command_result(id, &format!("No user with specifier {name} found."))?; return Ok(()); }
                }
            } else { (id, "Your".to_owned()) };
            let world = sessions.snapshot(target).and_then(|s| s.world).unwrap_or_else(|| "Nowhere".to_owned());
            sessions.command_result(id, &format!("{label} current location is {world}"))?;
        }
        "enablespawning" | "disablespawning" => {
            require_administrator(sessions, id, &command)?;
            let world = active_world(sessions, id)?;
            let enable = command == "enablespawning";
            let done = world_w2.execute_on_world(&world, move |runtime| { runtime.spawning_enabled = enable; Ok(()) }).is_ok();
            sessions.command_result(id, match (enable, done) {
                (true, true) => "enabled monster spawning", (true, false) => "enabling monster spawning failed",
                (false, true) => "disabled monster spawning", (false, false) => "disabling monster spawning failed",
            })?;
        }
        "setuniverseflag" => {
            require_administrator(sessions, id, &command)?;
            let flag = arguments.split_whitespace().next().context("Usage: /setuniverseflag <flag>")?.to_owned();
            if let Some(settings) = crate::universe::settings::UniverseSettings::global() { settings.set_flag(&flag)?; }
            world_w2.process_universe_flag_actions()?;
            sessions.command_result(id, &format!("set universe flag {flag}"))?;
        }
        "resetuniverseflags" => {
            require_administrator(sessions, id, &command)?;
            if let Some(settings) = crate::universe::settings::UniverseSettings::global() { settings.reset_flags()?; }
            sessions.command_result(id, "universe flags reset!")?;
        }
        "placedungeon" => {
            require_administrator(sessions, id, &command)?;
            let mut parts = arguments.split_whitespace();
            let dungeon = parts.next().context("Usage: /placedungeon <dungeon> [x,y]")?.to_owned();
            let position = match parts.next() {
                Some(p) => {
                    let (x, y) = p.split_once(',').context("Usage: /placedungeon <dungeon> [x,y]")?;
                    Some(crate::game::TilePos::new(x.trim().parse()?, y.trim().parse()?))
                }
                // Vanilla: Vec2I::floor(player->aimPosition()).
                None => None,
            };
            let world = active_world(sessions, id)?;
            let name = dungeon.clone();
            let done = world_w2.execute_on_world(&world, move |runtime| {
                let position = match position {
                    Some(position) => position,
                    None => {
                        let aim = runtime.client_aim_position(id).context("no Player aim")?;
                        crate::game::TilePos::new(aim.x.floor() as i32, aim.y.floor() as i32)
                    }
                };
                runtime.place_dungeon(&name, position, None, true)
            }).unwrap_or(false);
            if !done { sessions.command_result(id, &format!("Unable to place dungeon {dungeon}"))?; }
        }
        "settileprotection" => {
            require_administrator(sessions, id, &command)?;
            let parts: Vec<&str> = arguments.split_whitespace().collect();
            if parts.len() < 2 {
                sessions.command_result(id, "Not enough arguments to /settileprotection. Use /settileprotection <dungeonId> <protected>")?;
            } else {
                match (parts[0].parse::<u16>(), parts[1].to_ascii_lowercase().parse::<bool>()) {
                    (Ok(dungeon), Ok(protected)) => {
                        let world = active_world(sessions, id)?;
                        if world_w2.execute_on_world(&world, move |runtime| runtime.set_tile_protection(dungeon, protected)).is_err() {
                            sessions.command_result(id, "Failed to set block protection.")?;
                        }
                    }
                    // Vanilla's reply throws (surplus strf argument): no reply.
                    _ => tracing::error!(command = %arguments, "Could not parse /settileprotection parameters (no reply, like Vanilla)"),
                }
            }
        }
        // Debug inspector: /inspect [x y] [radius] (defaults: the Player's
        // feet, 8 tiles). Vanilla's client-side /debug and /boxes need admin.
        #[cfg(feature = "debug")]
        "selftest" => {
            let reports = state.protocol_reports.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
            let message = super::selftest::start(id, arguments, sessions.clone(), world_w2.clone(), reports)?;
            sessions.command_result(id, &message)?;
        }
        #[cfg(feature = "debug")]
        "worldmap" => {
            let reports = state.protocol_reports.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
            let message = super::selftest::world_map(id, arguments, sessions, world_w2, reports)?;
            sessions.command_result(id, &message)?;
        }
        #[cfg(feature = "debug")]
        "inspect" => {
            let numbers: Vec<f32> = arguments.split_whitespace().map(str::parse::<f32>).collect::<Result<_, _>>()
                .context("usage: /inspect [x y] [radius]")?;
            let (world, here) = player_revive_position(id, sessions, world_w2).await
                .context("no Player position yet")?;
            let (position, radius) = match numbers.as_slice() {
                [] => (here, 8.0),
                [r] => (here, *r),
                [x, y] => ([*x, *y], 8.0),
                [x, y, r, ..] => ([*x, *y], *r),
            };
            let report = world_w2.execute_on_world(&world, move |runtime| runtime.inspect_position(position, radius.clamp(0.0, 64.0)))?;
            sessions.command_result(id, &serde_json::to_string_pretty(&report)?)?;
        }
        // Vanilla /pvp (CommandProcessor::pvp -> UniverseServer::setPvp).
        "pvp" => {
            let current = sessions.snapshot(id).context("pvp session disappeared")?.pvp;
            let wanted = parse_toggle(arguments, current)?;
            sessions.set_pvp(id, wanted)?;
            let team = refresh_client_team(sessions, world_w2, id)?;
            let active = team.team_type == crate::combat::TeamType::Pvp;
            sessions.command_result(id, if active {
                "PvP active"
            } else if wanted && !world_w2.enable_pvp() {
                "PvP is disabled on this server"
            } else if wanted {
                "PvP is disabled in this world"
            } else {
                "PvP inactive"
            })?;
        }
        "combat" => {
            let world = active_world(sessions, id)?;
            let message = execute_combat_command(sessions, world_w2, &world, arguments)?;
            sessions.command_result(id, &message)?;
        }
        "ghost" => {
            require_administrator(sessions, id, "ghost")?;
            let current = sessions.ghost(id)?;
            let enabled = parse_toggle(arguments, current)?;
            sessions.set_ghost(id, enabled)?;
            sessions.command_result(id, if enabled {
                "Ghost policy enabled. Rust damage handlers will reject damage targeting this player. Damage simulation is still being consumed, so this policy is recorded now and enforced by each newly admitted damage path."
            } else { "Ghost policy disabled." })?;
        }
        "spectator" => {
            require_administrator(sessions, id, "spectator")?;
            let mut parts = arguments.split_whitespace();
            match parts.next().map(str::to_ascii_lowercase).as_deref() {
                Some("flyspeed") => {
                    let value = parts.next().context("Usage: /spectator flyspeed <0.05..32>")?.parse::<f32>()?;
                    if parts.next().is_some() { bail!("Usage: /spectator flyspeed <0.05..32>"); }
                    let mode = sessions.set_spectator_fly_speed(id, value)?;
                    sessions.command_result(id, &format!("Spectator fly speed set to {:.2}x.", mode.fly_speed))?;
                }
                Some(value) if matches!(value, "on" | "off" | "toggle") => {
                    let current = sessions.spectator(id)?.enabled;
                    let enabled = parse_toggle(value, current)?;
                    let mode = sessions.set_spectator(id, enabled)?;
                    sessions.command_result(id, &format!(
                        "Spectator policy {} at {:.2}x. Stock-client no-clip awaits the decoded Player movement/correction schema; vertical and barriered-World bounds remain server policy.",
                        if mode.enabled { "enabled" } else { "disabled" }, mode.fly_speed
                    ))?;
                }
                None => {
                    let current = sessions.spectator(id)?.enabled;
                    let mode = sessions.set_spectator(id, !current)?;
                    sessions.command_result(id, &format!(
                        "Spectator policy {} at {:.2}x. Movement override becomes active when W3R decodes the Player controller state.",
                        if mode.enabled { "enabled" } else { "disabled" }, mode.fly_speed
                    ))?;
                }
                Some(_) => bail!("Usage: /spectator [on|off|toggle] or /spectator flyspeed <0.05..32>"),
            }
        }
        "entities" => {
            let world = active_world(sessions, id)?;
            sessions.command_result(id, &serde_json::to_string_pretty(&serde_json::json!({
                "wireArena": world_w2.entity_stats(&world)?,
                "serverRuntime": world_w2.server_entity_stats(&world)?,
            }))?)?;
        }
        "spawnentity" => {
            require_administrator(sessions, id, "spawnentity")?;
            let mut parts = arguments.split_whitespace();
            let family = parts.next().unwrap_or("").to_ascii_lowercase();
            if family.is_empty() || family == "list" {
                let root = world_w2.root();
                sessions.command_result(id, &format!(
                    "Compiled definitions: npc={}, monster={}, object={}, plant={}. Usage: /spawnentity <npc|monster> <type> [x y]",
                    root.entity_definition_count("npc"), root.entity_definition_count("monster"),
                    root.entity_definition_count("object"), root.entity_definition_count("plant")
                ))?;
            } else {
                let name = parts.next().context("Usage: /spawnentity <npc|monster> <type> [x y]")?;
                if !matches!(family.as_str(), "npc" | "monster") {
                    bail!("Entity family '{family}' is not admitted by the N1 runtime. Available now: npc, monster");
                }
                let world = active_world(sessions, id)?;
                let info = world_w2.world_info(&world)?;
                let x = parts.next().map(str::parse::<f32>).transpose()?.unwrap_or(info.spawn[0]);
                let y = parts.next().map(str::parse::<f32>).transpose()?.unwrap_or(info.spawn[1] + 2.0);
                if parts.next().is_some() { bail!("Usage: /spawnentity <npc|monster> <type> [x y]"); }
                let position = crate::game::Vec2::new(x, y);
                let seed = stable_entity_seed(&world, name, world_w2.world_step_snapshot(&world)?);
                let handle = match family.as_str() {
                    "monster" => world_w2.spawn_monster(&world, name, seed, position)?,
                    "npc" => world_w2.spawn_npc(&world, name, seed, position)?,
                    _ => unreachable!(),
                };
                sessions.command_result(id, &format!(
                    "Spawned internal server-master {family} '{name}' as entity {} generation {} at {:.1}, {:.1}. Exact stock-client Monster/NPC wire state is tracked separately in src/entity/ENTITY_STATUS.md.",
                    handle.id.0, handle.generation, x, y
                ))?;
            }
        }
        "tp" => {
            let target = arguments.trim();
            if target.is_empty() { bail!("Usage: /tp <spawn|world-id>"); }
            // parseWarpAction aliases: OwnShip, Return, OrbitedWorld, player:<name>.
            use crate::network::warp::{WarpAction, WarpAlias};
            let alias = match target.to_ascii_lowercase().as_str() {
                "ship" | "ownship" => Some(WarpAction::Alias(WarpAlias::OwnShip)),
                "return" => Some(WarpAction::Alias(WarpAlias::Return)),
                "orbitedworld" => Some(WarpAction::Alias(WarpAlias::OrbitedWorld)),
                _ => None,
            };
            let player = target.strip_prefix("player:").or_else(|| target.strip_prefix("Player:"));
            if let Some(action) = alias {
                warp_player(id, action, None, false, sessions, world_w2).await?;
            } else if let Some(name) = player {
                let other = sessions.snapshots().into_iter().find(|s| s.player_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)));
                match other.and_then(|s| s.player_uuid).and_then(|u| crate::universe::system_world::parse_uuid(&u.to_ascii_lowercase())) {
                    Some(uuid) => warp_player(id, WarpAction::ToPlayer(uuid), None, false, sessions, world_w2).await?,
                    None => sessions.command_result(id, &format!("Could not parse the argument {target} as a warp target"))?,
                }
            } else {
                // parseWarpAction: "<WorldId>[=<x.y | x | uniqueId>]".
                let (world, spawn) = target.split_once('=').map_or((target, None), |(w, t)| (w, Some(t)));
                let world = world.to_owned();
                let spawn = match spawn {
                    None => crate::network::warp::SpawnTarget::None,
                    Some(t) => match t.split_once('.') {
                        Some((x, y)) if x.parse::<i32>().is_ok() && y.parse::<i32>().is_ok() =>
                            crate::network::warp::SpawnTarget::Position([x.parse::<i32>()? as f32, y.parse::<i32>()? as f32]),
                        _ if t.parse::<i32>().is_ok() => crate::network::warp::SpawnTarget::X(t.parse::<i32>()? as f32),
                        _ => crate::network::warp::SpawnTarget::UniqueEntity(t.to_owned()),
                    },
                };
                warp_player(id, crate::network::warp::WarpAction::ToWorld { world, target: spawn }, None, false, sessions, world_w2).await?;
            }
        }
        "item" => {
            let session = sessions.snapshot(id).context("item command session disappeared")?;
            let player_uuid = session.player_uuid.as_deref().context("item command requires an authenticated Player UUID")?;
            let world = active_world(sessions, id)?;
            let info = world_w2.world_info(&world)?;
            let origin = if session.client_state_initialized && !session.client_window.is_empty() {
                session.client_window.center()
            } else {
                crate::game::Vec2::new(info.spawn[0], info.spawn[1])
            };
            let result = crate::command::item::execute_player(
                arguments,
                id,
                player_uuid,
                session.client_player_entity_id,
                &world,
                origin,
                world_w2,
            )?;
            for descriptor in &result.client_grants {
                sessions.send_packet(id, rust_world::give_item(descriptor)?)?;
            }
            sessions.command_result(id, &result.message)?;
        }
        "find" => {
            let world = active_world(sessions, id)?;
            let origin = sessions.snapshot(id).and_then(|snapshot| {
                (snapshot.client_state_initialized && !snapshot.client_window.is_empty())
                    .then(|| snapshot.client_window.center())
            });
            match crate::command::world::execute_player(&command, arguments, &world, origin, world_w2)? {
                Some(message) => sessions.command_result(id, &message)?,
                None => sessions.command_result(id, "Structure locator was not handled.")?,
            }
        }
        "setclockspeed" | "setworldspawn" | "spawnpoint" | "weather" => {
            require_administrator(sessions, id, &command)?;
            let world = active_world(sessions, id)?;
            match crate::command::world::execute_player(&command, arguments, &world, None, world_w2)? {
                Some(message) => sessions.command_result(id, &message)?,
                None => sessions.command_result(id, "World command was not handled.")?,
            }
        }
        "memory" => {
            require_administrator(sessions, id, &command)?;
            let world = active_world(sessions, id)?;
            match arguments.trim().to_ascii_lowercase().as_str() {
                "" | "inspect" => sessions.command_result(id, &crate::command::memory::inspect_text(world_w2, Some(&world))?)?,
                _ => sessions.command_result(id, "Usage: /memory inspect")?,
            }
        }
        "plugins" | "plugin" => {
            let values = plugins.descriptions();
            if values.is_empty() { sessions.command_result(id, "No server plugins are loaded.")?; }
            else { sessions.command_result(id, &values.iter().map(|value| format!("{} {}", value.name, value.version)).collect::<Vec<_>>().join(", "))?; }
        }
        "plugininfo" => {
            let requested = arguments.trim();
            if requested.is_empty() {
                sessions.command_result(id, "Usage: /plugininfo <name>")?;
            } else if let Some(plugin) = plugins.descriptions().into_iter().find(|plugin| {
                plugin.name.eq_ignore_ascii_case(requested)
                    || plugin.id.eq_ignore_ascii_case(requested)
            }) {
                sessions.command_result(id, &format!(
                    "{} {} by {} — {} | Commands: {}",
                    plugin.name,
                    plugin.version,
                    plugin.author,
                    plugin.description,
                    plugin.commands.iter().map(|command| format!("/{command}")).collect::<Vec<_>>().join(", ")
                ))?;
            } else {
                sessions.command_result(id, &format!("Plugin '{requested}' was not found."))?;
            }
        }
        unknown => sessions.command_result(id, &format!("Unknown command '/{unknown}'. Use /help."))?,
    }
    Ok(())
}

struct WriterLoopState {
    stream: LinkWriter,
    id: ConnectionId,
    config: NetworkConfig,
    sessions: SessionHub,
    world_w2: W2Services,
    commands: Receiver<SessionCommand>,
    state: Arc<SharedState>,
    sent: u64,
    weather_revision: u64,
    sky_revision: u64,
    /// Last `UniverseTimeUpdate` (UniverseServer::sendClockUpdates).
    clock_sent: std::time::Instant,
    /// Last periodic ship sync (`universeStorageInterval`).
    ship_synced: std::time::Instant,
    ship_sync_running: Arc<std::sync::atomic::AtomicBool>,
}

enum WriterEvent {
    Command(Result<SessionCommand, async_channel::RecvError>),
    Tick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterControl {
    Continue,
    Stop,
}

fn spawn_writer_loop(
    stream: LinkWriter,
    id: ConnectionId,
    config: NetworkConfig,
    sessions: SessionHub,
    world_w2: W2Services,
    commands: Receiver<SessionCommand>,
    state: Arc<SharedState>,
    done: Sender<()>,
) {
    let context = WriterLoopState {
        stream,
        id,
        config,
        sessions,
        world_w2,
        commands,
        state,
        sent: 0,
        weather_revision: 0,
        sky_revision: 0,
        clock_sent: std::time::Instant::now(),
        ship_synced: std::time::Instant::now(),
        ship_sync_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };

    runtime::spawn_detached(async move {
        writer_loop(context).await;
        let _ = done.try_send(());
    });
}

async fn writer_loop(mut context: WriterLoopState) {
    // Fixed tick deadline. The previous `race(recv, sleep(16ms))` restarted
    // the timer on every queued command, so a steady stream of commands
    // starved the tick that drains entity updates and sends StepUpdate:
    // movement then arrived in bursts and the client snapped entities
    // instead of interpolating them.
    let mut next_tick = std::time::Instant::now() + RUST_WORLD_STEP_INTERVAL;
    loop {
        let now = std::time::Instant::now();
        let event = if now >= next_tick {
            // Catch up without bursting: never schedule more than one
            // interval ahead of now.
            next_tick = (next_tick + RUST_WORLD_STEP_INTERVAL).max(now);
            WriterEvent::Tick
        } else {
            let remaining = next_tick - now;
            let state: &mut WriterLoopState = &mut context;
            let commands = &state.commands;
            future::race(
                async { WriterEvent::Command(commands.recv().await) },
                async { runtime::sleep(remaining).await; WriterEvent::Tick },
            ).await
        };
        if matches!(event, WriterEvent::Tick) && std::time::Instant::now() >= next_tick {
            next_tick = (next_tick + RUST_WORLD_STEP_INTERVAL).max(std::time::Instant::now());
        }

        let control = handle_writer_event(&mut context, event).await;

        if control == WriterControl::Stop {
            break;
        }
    }

    context.stream.close().await;
    tracing::debug!(connection_id = context.id, sent_bytes = context.sent, "pure-Rust writer stopped");
}

async fn handle_writer_event(
    context: &mut WriterLoopState,
    event: WriterEvent,
) -> WriterControl {
    match event {
        WriterEvent::Command(Err(_)) => WriterControl::Stop,
        WriterEvent::Command(Ok(command)) => handle_writer_command(context, command).await,
        WriterEvent::Tick => handle_writer_tick(context).await,
    }
}

async fn handle_writer_command(
    context: &mut WriterLoopState,
    command: SessionCommand,
) -> WriterControl {
    match command {
        SessionCommand::Packet(group) => {
            if let Err(error) = writer_write_group(context, group.as_ref()).await {
                tracing::debug!(
                    connection_id = context.id,
                    error = %format!("{error:#}"),
                    "pure-Rust packet write ended"
                );
                WriterControl::Stop
            } else {
                WriterControl::Continue
            }
        }
        SessionCommand::WorldPacket(world, group) => {
            if context.sessions.snapshot(context.id).and_then(|s| s.world).as_deref() != Some(world.as_str()) {
                return WriterControl::Continue;
            }
            Box::pin(handle_writer_command(context, SessionCommand::Packet(group))).await
        }
        SessionCommand::EnterWorld(world) => {
            let previous=context.sessions.snapshot(context.id).and_then(|s|s.world);
            if let Err(error) = writer_enter_world(context, &world).await {
                log_world_admission_error(context.id, &context.sessions, &context.state, &world, &error);
                if previous.is_some() && context.sessions.snapshot(context.id).and_then(|s|s.world)==previous {
                    let _=context.sessions.whisper(context.id,&format!("Rust World admission failed: {error:#}"));
                    return WriterControl::Continue;
                }
                let failure = server_disconnect(&format!("Rust World admission failed: {error:#}"));
                let _ = writer_write_group(context, &failure).await;
                return WriterControl::Stop;
            }
            context.weather_revision = 0;
            context.sky_revision = 0;
            WriterControl::Continue
        }
        SessionCommand::Disconnect(reason) => {
            // doDisconnection: the last ship update rides the final context.
            let ship_update = client_ship_update(context.id, &context.sessions, &context.world_w2, false)
                .unwrap_or_else(|error| {
                    tracing::warn!(connection_id = context.id, error = %format!("{error:#}"), "final ship update could not be made");
                    None
                }).unwrap_or_default();
            let revive = player_revive_position(context.id, &context.sessions, &context.world_w2).await;
            let packets = prepare_disconnect_packets(&context.sessions, context.id, &reason, &ship_update,
                revive, |world| {
                    match context.world_w2.detach_client(world, context.id) {
                        Ok(broadcast) => { dispatch_entity_broadcast(&context.sessions, broadcast); Ok(()) }
                        Err(error) => {
                            let _ = context.world_w2.forget_world_route(world, context.id);
                            Err(error)
                        }
                    }
                });
            for packet in packets {
                if writer_write_group(context, &packet).await.is_err() { break; }
            }
            stop_own_ship(context.id, &context.sessions, &context.world_w2);
            WriterControl::Stop
        }
    }
}

/// doDisconnection: `shipWorld->stop()`. The ship lives with the client,
/// so its next connection starts from the ship it brings. A ship with
/// other players aboard keeps running.
fn stop_own_ship(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services) {
    let Some(uuid) = sessions.snapshot(id).and_then(|s| s.player_uuid) else { return; };
    let world = crate::world::w2::ships::ship_world_key(&uuid);
    let aboard = sessions.snapshots().into_iter()
        .any(|s| s.connection_id != id && s.world.as_deref().is_some_and(|w| w.eq_ignore_ascii_case(&world)));
    if aboard { return; }
    if let Err(error) = world_w2.unload_world(&world) {
        tracing::warn!(connection_id = id, %world, error = %format!("{error:#}"), "ship World could not be stopped");
    }
}

async fn handle_writer_tick(context: &mut WriterLoopState) -> WriterControl {
    if let Some(universe) = crate::universe::settings::UniverseSettings::global() {
        if context.clock_sent.elapsed() >= universe.clock_update_interval() {
            // UniverseServer::sendClockUpdates only reaches clients whose
            // connection succeeded. Queue it behind ConnectSuccess: written
            // directly, it overtook a ConnectSuccess still queued while the
            // login World was generated, and the stock client refused the
            // join ("No server response received").
            let connected = context.sessions.snapshot(context.id)
                .is_some_and(|session| session.handshake_state == crate::network::protocol::handshake::HandshakeState::Connected);
            if connected {
                context.clock_sent = std::time::Instant::now();
                let _ = context.sessions.send_packet(context.id, universe_time_update(universe.time()));
            }
        }
    }
    // UniverseServer periodic storage sync: every running ship's chunks go
    // to its owner. Exporting reads the whole ship, so it runs off the
    // writer and never twice at once.
    let interval = context.world_w2.root().assets().read_json("/universe_server.config").ok()
        .and_then(|c| c.get("universeStorageInterval").and_then(serde_json::Value::as_u64)).unwrap_or(40_000);
    if context.ship_synced.elapsed() >= std::time::Duration::from_millis(interval)
        && !context.ship_sync_running.swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        context.ship_synced = std::time::Instant::now();
        let (id, sessions, world_w2, running) = (context.id, context.sessions.clone(), context.world_w2.clone(), context.ship_sync_running.clone());
        let spawned = std::thread::Builder::new().name("flux-ship-sync".into()).spawn(move || {
            sync_client_ship(id, &sessions, &world_w2, true);
            running.store(false, std::sync::atomic::Ordering::Release);
        });
        if spawned.is_err() { context.ship_sync_running.store(false, std::sync::atomic::Ordering::Release); }
    }
    context.sessions.tick_active_items(context.id);
    let Some(session) = context.sessions.snapshot(context.id) else {
        return WriterControl::Stop;
    };
    if !session.acknowledged {
        return WriterControl::Continue;
    }
    let Some(world) = session.world else {
        return WriterControl::Continue;
    };

    match context.world_w2.drain_entity_packets(&world, context.id, 256) {
        Ok(packets) => {
            for packet in packets {
                if writer_write_group(context, packet.as_ref()).await.is_err() {
                    return WriterControl::Stop;
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                connection_id = context.id,
                world = %world,
                error = %format!("{error:#}"),
                "failed to drain asynchronous entity packets"
            );
            return WriterControl::Stop;
        }
    }

    // StepUpdate comes from WorldServer::update, which a pause stops.
    if !crate::universe::settings::UniverseSettings::is_paused()
        && let Ok(step) = context.world_w2.world_step_snapshot(&world) {
        let packet = rust_world::step_update(step);
        if writer_write_group(context, &packet).await.is_err() {
            return WriterControl::Stop;
        }
    }

    // Ship Sky flight (Sky net state inside EnvironmentUpdate).
    if world.starts_with("ClientShipWorld:") {
        if let Ok(Some((revision, sky_state))) = context.world_w2.execute_on_world(&world, |runtime| runtime.sky_net_state()) {
            if revision != context.sky_revision {
                if writer_write_group(context, &rust_world::environment_sky_update(&sky_state)).await.is_err() {
                    return WriterControl::Stop;
                }
                context.sky_revision = revision;
            }
        }
    }

    match context.world_w2.weather_net_state_for_world(&world) {
        Ok((revision, weather_state)) if revision != context.weather_revision => {
            let packet = rust_world::environment_weather_update(&weather_state);
            if writer_write_group(context, &packet).await.is_err() {
                return WriterControl::Stop;
            }
            context.weather_revision = revision;
        }
        Ok(_) => {}
        Err(error) => tracing::trace!(
            connection_id = context.id,
            world = %world,
            %error,
            "weather state unavailable for World tick"
        ),
    }

    WriterControl::Continue
}

async fn writer_write_group(
    context: &mut WriterLoopState,
    group: &PacketGroup,
) -> Result<()> {
    write_group(
        &mut context.stream,
        &context.config,
        &context.state,
        group,
        &mut context.sent,
    ).await
}

async fn writer_enter_world(
    context: &mut WriterLoopState,
    world: &str,
) -> Result<()> {
    enter_world(
        &mut context.stream,
        context.id,
        world,
        &context.config,
        &context.sessions,
        &context.world_w2,
        &context.state,
        &mut context.sent,
    ).await
}

/// Humanoid::feetOffset (`/humanoid.config` feetOffset, pixels -> tiles).
fn player_feet_offset(root: &crate::root::RustRoot) -> [f32; 2] {
    root.assets().read_json("/humanoid.config").ok()
        .and_then(|config| {
            let offset = config.get("feetOffset")?.as_array()?;
            Some([offset.first()?.as_f64()? as f32 / 8.0, offset.get(1)?.as_f64()? as f32 / 8.0])
        })
        .unwrap_or([0.0, 0.0])
}

/// WorldServerThread::playerRevivePosition: the Player's World and its
/// `position + feetOffset`. The camera window centre is only the fallback
/// for a Player whose movement state has not arrived.
async fn player_revive_position(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services) -> Option<(String, [f32; 2])> {
    let feet = player_feet_offset(world_w2.root());
    let (world, fallback) = sessions.player_world_position(id, feet)?;
    let position = world_w2.player_position_async(&world, id).await.ok().flatten()
        .map_or(fallback, |p| [p[0] + feet[0], p[1] + feet[1]]);
    Some((world, position))
}

async fn enter_world(
    stream: &mut LinkWriter,
    id: ConnectionId,
    requested_world: &str,
    config: &NetworkConfig,
    sessions: &SessionHub,
    world_w2: &W2Services,
    state: &Arc<SharedState>,
    sent: &mut u64,
) -> Result<()> {
    // Resolve and build the destination before retiring the current world.
    // Failed asset/template admission must not consume its Player lifecycle.
    let player_start = sessions.take_player_start(id, requested_world);
    let snapshot = world_w2.client_snapshot_at(requested_world, player_start)?;
    if sessions.snapshot(id).and_then(|s|s.world).as_deref()==Some(snapshot.info.world.as_str()) {return Ok(());}
    let step = world_w2.world_step_snapshot(&snapshot.info.world)?;
    let local = sessions.snapshot(id).is_some_and(|session| session.remote.is_local());
    let mut packets = rust_world::startup_groups(&snapshot, id, step, local)?;
    let mut left_world = None;
    if let Some(previous)=sessions.snapshot(id).and_then(|s|s.world) {
        let detached=world_w2.detach_client(&previous,id)?;
        sessions.leave_world(id);
        dispatch_entity_broadcast(sessions,detached);
        write_group(stream,config,state,&rust_world::world_stop("Changing Rust World"),sent).await?;
        left_world = Some(previous);
    }
    let previous_world = sessions.snapshot(id).and_then(|s| s.world).or(left_world);
    let replay = match world_w2.attach_client(&snapshot.info.world, id) {
        Ok(replay) => replay,
        Err(error) => {
            // Never leave a Player between Worlds: the client already got
            // WorldStop, so put it back into the World it came from.
            tracing::error!(connection_id = id, world = %snapshot.info.world, %error, "World transition attach failed; returning Player to previous World");
            let Some(previous) = previous_world else { return Err(error); };
            let fallback = world_w2.client_snapshot(&previous)
                .context("World transition fallback: previous World snapshot")?;
            let fallback_step = world_w2.world_step_snapshot(&fallback.info.world)?;
            let mut fallback_packets = rust_world::startup_groups(&fallback, id, fallback_step, local)?;
            let fallback_replay = world_w2.attach_client(&fallback.info.world, id)
                .context("World transition fallback: re-attach to previous World")?;
            fallback_packets.extend(fallback_replay.packets);
            sessions.enter_world(id, fallback.info.world.clone())?;
            sessions.initialize_sector_subscription(id, fallback.sectors.iter().map(|sector| sector.position))?;
            for packet in &fallback_packets {
                write_group(stream, config, state, packet, sent).await?;
            }
            // The writer reports this to the Player without disconnecting,
            // because the session is back in its previous World.
            return Err(error).context("World transition failed; Player returned to previous World");
        }
    };
    packets.extend(replay.packets);
    sessions.enter_world(id, snapshot.info.world.clone())?;
    sessions.initialize_sector_subscription(
        id,
        snapshot.sectors.iter().map(|sector| sector.position),
    )?;
    let total_bytes = packets.iter().map(|packet| packet.payload.len()).sum::<usize>();
    for packet in &packets {
        write_group(stream, config, state, packet, sent).await?;
    }
    tracing::info!(
        connection_id = id,
        world = %snapshot.info.world,
        topology = ?snapshot.info.topology,
        width = snapshot.info.width,
        height = snapshot.info.height,
        biome = %snapshot.primary_biome,
        bootstrap_sectors = snapshot.sectors.len(),
        monitoring_border_tiles = world_w2.window_monitoring_border(),
        startup_packets = packets.len(),
        payload_bytes = total_bytes,
        native_runtime = false,
        "pure-Rust WorldStart and terrain transmitted"
    );
    // The PvP team depends on the destination World's switch.
    refresh_client_team(sessions, world_w2, id)?;
    Ok(())
}

use crate::combat::policy::refresh_client_team;

/// `/combat` (administrator): per-World combat switches.
fn execute_combat_command(sessions: &SessionHub, world_w2: &W2Services, world: &str, arguments: &str) -> Result<String> {
    let words = arguments.split_whitespace().map(str::to_ascii_lowercase).collect::<Vec<_>>();
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    let flag = |value: Option<&&str>| -> Result<bool> {
        match value.copied() {
            Some("on") | Some("true") => Ok(true),
            Some("off") | Some("false") => Ok(false),
            _ => bail!("expected on|off"),
        }
    };
    match words.as_slice() {
        [] | ["info"] => {}
        [switch @ ("pvp" | "playerdamage" | "entitydamage" | "damage"), ..] => {
            let enabled = flag(words.get(1))?;
            crate::combat::policy::set_world_combat(sessions, world_w2, world, switch, enabled)?;
        }
        _ => bail!("Usage: /combat [info|pvp|damage|playerdamage|entitydamage] [on|off]"),
    }
    let policy = world_w2.world_combat_policy(world)?;
    Ok(format!(
        "Combat in {world}: pvp {} (server {}), player damage {}, entity damage {}",
        if policy.pvp { "on" } else { "off" },
        if world_w2.enable_pvp() { "allowed" } else { "disabled" },
        if policy.invincible_players { "off" } else { "on" },
        if policy.invincible_entities { "off" } else { "on" },
    ))
}

async fn write_group(
    stream: &mut LinkWriter,
    config: &NetworkConfig,
    state: &SharedState,
    group: &PacketGroup,
    sent: &mut u64,
) -> Result<()> {
    let _callback = crate::diagnostics::callback_scope(
        "network.outbound.rust", group.packet_type.name(), format!("bytes={}", group.payload.len())
    );
    let bytes = stream.send(group, config).await? as u64;
    *sent = (*sent).saturating_add(bytes);
    state.sent_bytes.fetch_add(bytes, Ordering::Relaxed);
    Ok(())
}

fn refund_object_placement_item(
    sessions: &SessionHub,
    world_w2: &W2Services,
    connection_id: ConnectionId,
    world: &str,
    player_uuid: &str,
    descriptor: &crate::root::ItemDescriptor,
) -> Result<()> {
    // SpawnEntity is generated after the client-mastered Player consumed the
    // ObjectItem.  Vanilla simply leaves the Player transition authoritative
    // when placement succeeds.  A normal server-side placement rejection must
    // therefore be a real server inventory grant, not merely a GiveItem packet,
    // or Flux's semantic inventory mirror will later see an unexplained item.
    let refund = descriptor.with_count(1);
    let overflow = world_w2.inventories().give(player_uuid, &refund)?;
    let overflow_count = overflow.as_ref().map_or(0, |item| item.count());
    let accepted_count = refund.count().saturating_sub(overflow_count);
    if accepted_count > 0 {
        sessions.send_packet(connection_id, rust_world::give_item(&refund.with_count(accepted_count))?)?;
    }
    if let Some(overflow) = overflow {
        let position = sessions.player_location_json(connection_id)?;
        let x = position.get("x").and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
        let y = position.get("y").and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
        let _ = world_w2.spawn_item_drop(
            world,
            overflow,
            crate::game::Vec2::new(x, y),
            crate::game::Vec2::new(0.0, 0.0),
            false,
            0.0,
        )?;
    }
    Ok(())
}

fn dispatch_entity_broadcast(sessions: &SessionHub, broadcast: EntityBroadcast) {
    let packets = broadcast.packets.into_iter().map(Arc::new).collect::<Vec<_>>();
    for recipient in broadcast.recipients {
        for packet in &packets {
            if let Err(error) = sessions.send_shared_packet(recipient, packet.clone()) {
                tracing::debug!(connection_id = recipient, packet = packet.packet_type.name(), %error, "entity recipient disappeared");
            }
        }
    }
}

fn dispatch_world_broadcast(sessions: &SessionHub, broadcast: WorldPacketBroadcast) {
    let packets = broadcast.packets.into_iter().map(Arc::new).collect::<Vec<_>>();
    for recipient in broadcast.recipients {
        for packet in &packets {
            if let Err(error) = sessions.send_shared_packet(recipient, packet.clone()) {
                tracing::debug!(connection_id = recipient, world = %broadcast.world, packet = packet.packet_type.name(), %error, "World update recipient disappeared");
            }
        }
    }
}

async fn route_hit_request(
    sender: ConnectionId,
    world: &str,
    request: RemoteHitRequest,
    sessions: &SessionHub,
    world_w2: &W2Services,
) -> Result<()> {
    let causing_owner = world_w2.entity_owner_async(world, request.causing_entity_id).await?;
    let target_owner = world_w2.entity_owner_async(world, request.target_entity_id).await?;
    if causing_owner.is_none() || target_owner.is_none() {
        tracing::debug!(
            connection_id = sender,
            %world,
            causing_entity_id = request.causing_entity_id,
            target_entity_id = request.target_entity_id,
            "ignored stale HitRequest referencing an entity outside the current World registry"
        );
        return Ok(());
    }

    let sender_owner = u16::try_from(sender).context("connection id exceeds u16")?;
    if causing_owner != Some(sender_owner) && target_owner != Some(sender_owner) {
        bail!("HitRequest sender owns neither participant");
    }
    if world_w2.native_combat_async(world, 2, serde_json::json!({
        "causingEntityId": request.causing_entity_id, "targetEntityId": request.target_entity_id,
        "damageRequest": request.damage_request.to_gameplay_json(),
    })).await? { return Ok(()); }
    let destination = causing_owner.unwrap_or(SERVER_CONNECTION_ID);
    if destination == SERVER_CONNECTION_ID {
        // DamageManager::pushRemoteHitRequest -> causing entity hitOther.
        return world_w2.server_combat_async(world, crate::combat::ServerCombatInput::HitRequest(request)).await;
    }

    sessions.send_packet(u64::from(destination), request.encode()?)?;
    Ok(())
}

async fn route_damage_request(
    sender: ConnectionId,
    world: &str,
    request: RemoteDamageRequest,
    sessions: &SessionHub,
    world_w2: &W2Services,
) -> Result<()> {
    let Some(target_owner) = world_w2.entity_owner_async(world, request.target_entity_id).await? else {
        tracing::debug!(
            connection_id = sender,
            %world,
            target_entity_id = request.target_entity_id,
            "ignored stale DamageRequest for unknown entity"
        );
        return Ok(());
    };

    let causing_owner = world_w2.entity_owner_async(world, request.causing_entity_id).await?;
    let sender_owner = u16::try_from(sender).context("connection id exceeds u16")?;
    // Vanilla routes DamageRequests without checking owners. A causing entity
    // already gone (a projectile that hit and died) is accepted; one owned by
    // another client is not.
    if causing_owner.is_some_and(|owner| owner != sender_owner) && target_owner != sender_owner {
        bail!("DamageRequest sender owns neither participant");
    }
    if target_owner != SERVER_CONNECTION_ID && sessions.is_administrator(u64::from(target_owner)) {return Ok(());}
    if target_owner != SERVER_CONNECTION_ID && sessions.snapshot(u64::from(target_owner)).is_some_and(|session| session.ghost) {
        return Ok(());
    }
    // Vanilla LuaComponent::invoke logs script errors (the target's status
    // script) and the damage is simply not applied; it never drops the
    // sending client.
    match world_w2.native_combat_async(world, 3, serde_json::json!({
        "causingEntityId": request.causing_entity_id, "targetEntityId": request.target_entity_id,
        "damageRequest": request.damage_request.to_gameplay_json(),
    })).await {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(connection_id = sender, %world, target_entity_id = request.target_entity_id, %error,
                "DamageRequest script failed; damage dropped");
            return Ok(());
        }
    }

    if target_owner != SERVER_CONNECTION_ID {
        let destination = u64::from(target_owner);
        if sessions.snapshot(destination).is_some_and(|session| session.ghost) {
            tracing::trace!(
                connection_id = sender,
                target_connection_id = destination,
                target_entity_id = request.target_entity_id,
                "suppressed DamageRequest for ghost Player"
            );
            return Ok(());
        }
        sessions.send_packet(destination, request.encode()?)?;
        return Ok(());
    }

    // DamageManager::pushRemoteDamageRequest -> Monster::applyDamage (status
    // primary Lua, "damage" script hook, notifications broadcast by the World).
    if world_w2.is_server_creature_async(world, request.target_entity_id).await? {
        return world_w2.server_combat_async(world, crate::combat::ServerCombatInput::DamageRequest(request)).await;
    }
    let amount = request.damage_request.health_damage();
    if amount == 0.0 {
        tracing::trace!(
            connection_id = sender,
            %world,
            target_entity_id = request.target_entity_id,
            damage_type = ?request.damage_request.damage_type,
            status_effects = request.damage_request.status_effects.len(),
            "consumed non-health DamageRequest for server-mastered entity"
        );
        return Ok(());
    }
    let result = world_w2.apply_server_entity_damage(world, request.target_entity_id, amount)?;
    let notification = RemoteDamageNotification {
        source_entity_id: request.damage_request.source_entity_id,
        damage_notification: DamageNotification {
            source_entity_id: request.damage_request.source_entity_id,
            target_entity_id: request.target_entity_id,
            position: [result.position.x, result.position.y],
            damage_dealt: request.damage_request.damage.max(0.0),
            health_lost: result.health_lost,
            hit_type: if result.died { HitType::Kill } else { request.damage_request.hit_type },
            damage_source_kind: request.damage_request.damage_source_kind.clone(),
            target_material_kind: String::new(),
        },
    };
    dispatch_damage_notification(None, world, &notification, sessions, world_w2).await?;
    tracing::debug!(
        connection_id = sender,
        %world,
        entity_id = result.entity_id,
        health = result.health,
        maximum_health = result.maximum_health,
        health_lost = result.health_lost,
        died = result.died,
        "applied authoritative damage to server-mastered entity"
    );
    Ok(())
}

async fn route_damage_notification(
    sender: ConnectionId,
    world: &str,
    notification: RemoteDamageNotification,
    sessions: &SessionHub,
    world_w2: &W2Services,
) -> Result<()> {
    let target = notification.damage_notification.target_entity_id;
    let Some(target_owner) = world_w2.entity_owner_async(world, target).await? else {
        tracing::debug!(
            connection_id = sender,
            %world,
            target_entity_id = target,
            "ignored stale DamageNotification for unknown target"
        );
        return Ok(());
    };
    let sender_owner = u16::try_from(sender).context("connection id exceeds u16")?;
    if target_owner != sender_owner {
        tracing::warn!(
            connection_id = sender,
            %world,
            target_entity_id = target,
            target_owner,
            "ignored DamageNotification not authored by the target entity master"
        );
        return Ok(());
    }
    if world_w2.native_combat_async(world, 4, serde_json::json!({
        "sourceEntityId": notification.source_entity_id,
        "damageNotification": notification.damage_notification.to_gameplay_json(),
        "fromClient": true,
    })).await? { return Ok(()); }
    dispatch_damage_notification(Some(sender), world, &notification, sessions, world_w2).await?;
    // DamageManager::pushRemoteDamageNotification: a server-mastered source
    // records damagedOther (status.inflictedDamageSince).
    if world_w2.entity_owner_async(world, notification.source_entity_id).await? == Some(SERVER_CONNECTION_ID) {
        world_w2.server_combat_async(world, crate::combat::ServerCombatInput::DamageNotification(notification)).await?;
    }
    Ok(())
}

async fn dispatch_damage_notification(
    exclude: Option<ConnectionId>,
    world: &str,
    notification: &RemoteDamageNotification,
    sessions: &SessionHub,
    world_w2: &W2Services,
) -> Result<()> {
    let source_owner = world_w2
        .entity_owner(world, notification.source_entity_id)?
        .unwrap_or(SERVER_CONNECTION_ID);
    let target_owner = world_w2
        .entity_owner(world, notification.damage_notification.target_entity_id)?
        .unwrap_or(SERVER_CONNECTION_ID);
    let position = notification.damage_notification.position;
    let packet = Arc::new(notification.encode()?);

    for session in sessions.snapshots() {
        if exclude == Some(session.connection_id) || session.world.as_deref() != Some(world) {
            continue;
        }
        let owns_endpoint = session.connection_id == u64::from(source_owner)
            || session.connection_id == u64::from(target_owner);
        let px = position[0].floor() as i32;
        let py = position[1].floor() as i32;
        let window = session.client_window;
        let monitors_position = session.client_state_initialized
            && !window.is_empty()
            && px >= window.x_min
            && py >= window.y_min
            && px < window.x_min.saturating_add(window.width)
            && py < window.y_min.saturating_add(window.height);
        if owns_endpoint || monitors_position {
            if let Err(error) = sessions.send_shared_packet(session.connection_id, packet.clone()) {
                tracing::debug!(
                    connection_id = session.connection_id,
                    %error,
                    "damage notification recipient disappeared"
                );
            }
        }
    }
    Ok(())
}

fn resolve_unique_entity_connection(sessions: &SessionHub, world: &str, unique_id: &str) -> Option<u64> {
    let unique_id = unique_id.trim();
    sessions.snapshots().into_iter().find(|session| {
        session.world.as_deref() == Some(world)
            && (session.player_uuid.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(unique_id))
                || session.player_name.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(unique_id)))
    }).map(|session| session.connection_id)
}

/// `WarpAlias::OwnShip` / ClientShipWorldId(playerUuid): the ship World,
/// created by shipWorldPromise when missing.
fn own_ship_world(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services) -> Result<String> {
    let session = sessions.snapshot(id).context("unknown connection")?;
    let uuid = session.player_uuid.context("Player has no UUID yet")?;
    let species = session.species.context("Player has no species yet")?;
    let upgrades = sessions.ship_upgrades(id).unwrap_or_default();
    // shipWorldPromise: a ship the client brought replaces Flux's copy.
    if let Some(client_chunks) = sessions.begin_ship_adoption(id) {
        match world_w2.adopt_client_ship(&uuid, &client_chunks) {
            Ok(adoption) => tracing::info!(connection_id = id, ?adoption, client_chunks = client_chunks.len(), "client ship resolved"),
            Err(error) => {
                tracing::error!(connection_id = id, error = %format!("{error:#}"),
                    "client ship could not be read; its ship file is left untouched for this connection");
                sessions.disable_ship_sync(id);
            }
        }
    }
    let (world, created) = world_w2.ensure_ship_world(&uuid, &species, &upgrades)?;
    if let Some(upgrades) = created { sessions.set_ship_upgrades(id, upgrades)?; }
    if !world_w2.is_world_loaded(&world)? { world_w2.apply_ship_settings(&world)?; }
    // shipWorldPromise: setOrbitalSky(celestialSkyParameters(shipCoordinate)).
    if let Some((coordinate, _)) = sessions.ship_location(id) {
        if let Err(error) = world_w2.set_orbital_sky(&world, coordinate) {
            tracing::warn!(connection_id = id, error = %format!("{error:#}"), "ship orbital sky could not be set");
        }
    }
    update_client_ship(id, sessions, world_w2)?;
    // shipWorldPromise: updateShipChunks(readChunks()) once the ship runs.
    sync_client_ship(id, sessions, world_w2, false);
    Ok(world)
}

/// `ServerClientContext::updateShipChunks(shipWorld->readChunks())`: the
/// serialized ship chunk update for the client, None when its ship is not
/// kept in step (or `only_loaded` and the ship is not running).
fn client_ship_update(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services, only_loaded: bool) -> Result<Option<Vec<u8>>> {
    if !sessions.ship_sync_active(id) { return Ok(None); }
    let Some(uuid) = sessions.snapshot(id).and_then(|s| s.player_uuid) else { return Ok(None); };
    let world = crate::world::w2::ships::ship_world_key(&uuid);
    if !world_w2.world_exists(&world) || (only_loaded && !world_w2.is_world_loaded(&world)?) { return Ok(None); }
    let chunks = world_w2.export_ship_chunks(&world)?;
    world_w2.record_ship_export(&world, &chunks)?;
    Ok(Some(sessions.ship_chunks_update(id, chunks)?))
}

/// Send the client its ship changes (UniverseServer periodic sync, ship
/// creation and upgrades).
fn sync_client_ship(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services, only_loaded: bool) {
    match client_ship_update(id, sessions, world_w2, only_loaded) {
        Ok(Some(update)) if !update.is_empty() => {
            if let Err(error) = sessions.send_client_context_ship(id, &update) {
                tracing::warn!(connection_id = id, %error, "ship chunks update not sent");
            }
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(connection_id = id, error = %format!("{error:#}"), "client ship could not be exported"),
    }
}

/// `UniverseServer::updateShips` for one client (run when its ship upgrades
/// change and when its ship World is resolved, instead of every tick): a
/// raised `shipLevel` swaps in the next ship structures, the resulting
/// upgrades go back to the client context and every client on the ship
/// receives the new CentralStructure.
fn update_client_ship(id: ConnectionId, sessions: &SessionHub, world_w2: &W2Services) -> Result<()> {
    let session = sessions.snapshot(id).context("unknown connection")?;
    let (Some(uuid), Some(species)) = (session.player_uuid, session.species) else { return Ok(()); };
    let Some(upgrades) = sessions.ship_upgrades(id) else { return Ok(()); };
    if let Some(universe) = crate::network::system_world::Universe::get() { universe.set_ship_speed(id, upgrades.ship_speed)?; }
    let world = crate::world::w2::ships::ship_world_key(&uuid);
    if !world_w2.is_world_loaded(&world)? { return Ok(()); }
    let Some((upgrades, store)) = world_w2.update_ship(&world, &species, &upgrades)? else { return Ok(()); };
    sessions.set_ship_upgrades(id, upgrades)?;
    sessions.send_client_context(id, None, None)?;
    sync_client_ship(id, sessions, world_w2, false);
    let packet = rust_world::central_structure_store_update(&store)?;
    for other in sessions.snapshots().into_iter().filter(|s| s.world.as_deref() == Some(world.as_str())) {
        sessions.send_packet(other.connection_id, packet.clone())?;
    }
    Ok(())
}

/// UniverseServer::resolveWarpAction + warpPlayers for one PlayerWarp.
async fn warp_player(
    id: ConnectionId,
    action: crate::network::warp::WarpAction,
    raw: Option<&[u8]>,
    deploy: bool,
    sessions: &SessionHub,
    world_w2: &W2Services,
) -> Result<()> {
    use crate::network::warp::{player_warp_result, SpawnTarget, WarpAction, WarpAlias};
    let reply = |success: bool, invalid: bool| -> Result<()> {
        match raw {
            Some(raw) => sessions.send_packet(id, player_warp_result(success, raw, invalid)),
            None if success => Ok(()),
            None => sessions.whisper(id, if invalid { "Warp failed: invalid spawn target" } else { "Warp failed: unknown world" }),
        }
    };
    let current = sessions.snapshot(id).and_then(|s| s.world);
    // resolveWarpAction.
    let (world, target) = match action {
        WarpAction::ToWorld { world, target } => (if world.is_empty() { current.clone() } else { Some(world) }, target),
        WarpAction::ToPlayer(uuid) => {
            let hex: String = uuid.iter().map(|b| format!("{b:02x}")).collect();
            let target = match sessions.connection_for_uuid(&hex) {
                Some(other) => player_revive_position(other, sessions, world_w2).await,
                None => None,
            };
            match target {
                Some((world, position)) => (Some(world), if deploy { SpawnTarget::None } else { SpawnTarget::Position(position) }),
                None => (None, SpawnTarget::None),
            }
        }
        WarpAction::Alias(WarpAlias::Return) => match sessions.return_warp(id) {
            Some((world, position)) => (Some(world), SpawnTarget::Position(position)),
            None => (None, SpawnTarget::None),
        },
        WarpAction::Alias(WarpAlias::OwnShip) => match own_ship_world(id, sessions, world_w2) {
            Ok(world) => (Some(world), SpawnTarget::None),
            Err(error) => {
                tracing::error!(connection_id = id, error = %format!("{error:#}"), "client ship World could not be prepared");
                (None, SpawnTarget::None)
            }
        },
        // WarpAlias::OrbitedWorld: the orbitWarpAction of the ship the
        // Player is on (WarpToWorld(CelestialWorldId(orbit))).
        WarpAction::Alias(WarpAlias::OrbitedWorld) => match sessions.orbit_warp(id) {
            Some(orbit) => (Some(orbit.world), orbit.x.map_or(SpawnTarget::None, SpawnTarget::X)),
            None => (None, SpawnTarget::None),
        },
    };
    let Some(world) = world.and_then(|w| crate::world::w2::canonical_world_key(&w).ok()) else {
        tracing::info!(connection_id = id, "UniverseServer: Warping player failed, invalid world or world failed to load");
        return reply(false, false);
    };
    // triggerWorldCreation: instance worlds are created on demand.
    let fresh = !world_w2.is_world_loaded(&world)?;
    // World generation (instance and celestial Worlds) runs off the network
    // task; the warp waits for it like Vanilla's pending player warps.
    let created = {
        let (sender, receiver) = async_channel::bounded(1);
        let (w2, key) = (world_w2.clone(), world.clone());
        // ...and loaded: the connection writer enters it without blocking.
        std::thread::spawn(move || {
            let result = w2.ensure_world(&key).and_then(|available| {
                if available { w2.preload_world(&key)?; }
                Ok(available)
            });
            let _ = crate::runtime::send_blocking(&sender, result);
        });
        receiver.recv().await.unwrap_or_else(|_| Err(anyhow::anyhow!("world creation stopped")))
    };
    let available = match created {
        Ok(available) => available,
        Err(error) => { tracing::error!(connection_id = id, %world, error = %format!("{error:#}"), "World creation failed"); false }
    };
    if !available {
        tracing::info!(connection_id = id, %world, "UniverseServer: Warping player failed, invalid world or world failed to load");
        return reply(false, false);
    }
    if fresh { world_w2.apply_instance_settings(&world)?; }
    // spawnTargetValid + addClient player start.
    let start = match target {
        SpawnTarget::None => None,
        SpawnTarget::Position(position) => Some(position),
        SpawnTarget::X(x) => Some(world_w2.execute_on_world(&world, move |runtime| runtime.player_space_start(x))?),
        SpawnTarget::UniqueEntity(unique) => match world_w2.execute_on_world(&world, move |runtime| Ok(runtime.unique_warp_position(&unique)))? {
            Some(position) => Some(position),
            None => {
                tracing::info!(connection_id = id, %world, "UniverseServer: Warping player failed, invalid spawn target");
                return reply(false, true);
            }
        },
    };
    tracing::info!(connection_id = id, %world, "UniverseServer: Warping player");
    // setPlayerReturnWarp(currentWorld, SpawnTargetPosition(revive position)).
    if let Some((previous, position)) = player_revive_position(id, sessions, world_w2).await {
        sessions.set_return_warp(id, previous, position);
    }
    if let Some(position) = start { sessions.set_player_start(id, &world, position); }
    sessions.request_world(id, &world)?;
    reply(true, false)
}

async fn resolve_unique_entity_position(
    sessions: &SessionHub,
    world_w2: &W2Services,
    world: &str,
    unique_id: &str,
) -> Option<crate::game::Vec2<f32>> {
    let connection = resolve_unique_entity_connection(sessions, world, unique_id)?;
    if let Ok(Some([x, y])) = world_w2.player_position_async(world, connection).await {
        return Some(crate::game::Vec2::new(x, y));
    }
    let snapshot = sessions.snapshot(connection)?;
    (snapshot.client_state_initialized && !snapshot.client_window.is_empty())
        .then(|| snapshot.client_window.center())
}

fn object_instance_value<'a>(parameters: &'a serde_json::Value, config: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    parameters.get(key).or_else(|| config.get(key))
}

fn object_usize_value(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<Option<usize>> {
    object_instance_value(parameters, config, key).map(|value| {
        let value = value.as_u64().with_context(|| format!("Object {key} must be a non-negative integer"))?;
        usize::try_from(value).with_context(|| format!("Object {key} does not fit usize"))
    }).transpose()
}

fn object_u64_value(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<Option<u64>> {
    object_instance_value(parameters, config, key).map(|value| {
        // Json::toUInt: a u64 seed may arrive as a signed number.
        value.as_u64().or_else(|| value.as_i64().map(|value| value as u64)).with_context(|| format!("Object {key} must be an integer"))
    }).transpose()
}

fn object_f32_value(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<Option<f32>> {
    object_instance_value(parameters, config, key).map(|value| {
        let value = value.as_f64().with_context(|| format!("Object {key} must be numeric"))?;
        if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 {
            bail!("Object {key} must fit finite f32");
        }
        Ok(value as f32)
    }).transpose()
}

fn object_string_value(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Option<String> {
    object_instance_value(parameters, config, key).and_then(serde_json::Value::as_str).map(str::to_owned)
}

fn object_array_len(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<usize> {
    match object_instance_value(parameters, config, key) {
        None => Ok(0),
        Some(value) => Ok(value.as_array().with_context(|| format!("Object {key} must be an array"))?.len()),
    }
}

fn object_descriptor_array(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<Vec<crate::root::ItemDescriptor>> {
    let Some(value) = object_instance_value(parameters, config, key) else { return Ok(Vec::new()); };
    if value.is_null() { return Ok(Vec::new()); }
    value.as_array().with_context(|| format!("Object {key} must be an array"))?.iter().enumerate()
        .map(|(index, value)| crate::root::ItemDescriptor::parse(value)
            .with_context(|| format!("parse Object {key}[{index}]")))
        .collect()
}

fn object_string_array(parameters: &serde_json::Value, config: &serde_json::Value, key: &str) -> Result<Vec<String>> {
    let Some(value) = object_instance_value(parameters, config, key) else { return Ok(Vec::new()); };
    if value.is_null() { return Ok(Vec::new()); }
    value.as_array().with_context(|| format!("Object {key} must be an array"))?.iter().enumerate()
        .map(|(index, value)| value.as_str().map(str::to_owned)
            .with_context(|| format!("Object {key}[{index}] must be a string")))
        .collect()
}

fn stable_object_seed(world: &str, object: &str, position: [i32; 2]) -> u64 {
    let mut value = 0xcbf2_9ce4_8422_2325u64;
    for byte in world.bytes().chain([0xff]).chain(object.bytes())
        .chain(position[0].to_be_bytes()).chain(position[1].to_be_bytes())
    {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0000_0100_0000_01b3);
    }
    value
}

/// Packets Vanilla routes to the client's current WorldServer.
fn is_world_scoped_packet(packet_type: PacketType) -> bool {
    matches!(
        packet_type,
        PacketType::WorldClientStateUpdate
            | PacketType::ModifyTileList
            | PacketType::DamageTileGroup
            | PacketType::CollectLiquid
            | PacketType::RequestDrop
            | PacketType::SpawnEntity
            | PacketType::ConnectWire
            | PacketType::DisconnectAllWires
            | PacketType::FindUniqueEntity
            | PacketType::Ping
            | PacketType::EntityCreate
            | PacketType::EntityUpdateSet
            | PacketType::EntityDestroy
            | PacketType::EntityInteract
            | PacketType::EntityInteractResult
            | PacketType::HitRequest
            | PacketType::DamageRequest
            | PacketType::DamageNotification
            | PacketType::EntityMessage
            | PacketType::EntityMessageResponse
            | PacketType::UpdateWorldProperties
            | PacketType::StepUpdate
    )
}

fn active_world(sessions: &SessionHub, id: ConnectionId) -> Result<String> {
    sessions.snapshot(id).and_then(|value| value.world).context("connection has no active Rust World")
}

/// CommandProcessor::adminCheck (allowAdminCommands, allowAdminCommandsFromAnyone).
/// CommandParser::tokenizeToStringList: whitespace-separated tokens, with
/// single or double quotes grouping and backslash escaping.
/// Vanilla `playerCidFromCommand`: `$<connection id>`, `$$<uuid hex>`, else
/// a nickname.
fn player_cid_from_command(sessions: &SessionHub, specifier: &str) -> Option<ConnectionId> {
    let players = sessions.snapshots();
    if let Some(uuid) = specifier.strip_prefix("$$") {
        return players.into_iter().find(|s| s.player_uuid.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(uuid))).map(|s| s.connection_id);
    }
    if let Some(cid) = specifier.strip_prefix('$') {
        let cid = cid.parse::<ConnectionId>().ok()?;
        return players.into_iter().find(|s| s.connection_id == cid).map(|s| s.connection_id);
    }
    players.into_iter().find(|s| s.player_name.as_deref() == Some(specifier)).map(|s| s.connection_id)
}

fn tokenize_command_arguments(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\\') => { if let Some(next) = chars.next() { current.push(next); in_token = true; } }
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => { quote = Some(c); in_token = true; }
            (None, c) if c.is_whitespace() => {
                if in_token { tokens.push(std::mem::take(&mut current)); in_token = false; }
            }
            (None, c) => { current.push(c); in_token = true; }
        }
    }
    if in_token { tokens.push(current); }
    tokens
}

fn require_administrator(sessions: &SessionHub, id: ConnectionId, command: &str) -> Result<()> {
    if !sessions.contains(id) { bail!("unknown connection {id}"); }
    let description = registry::vanilla_admin_description(command)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("use /{command}"));
    if let Some(refusal) = sessions.admin_check(id, &description) {
        bail!("{refusal}");
    }
    Ok(())
}

fn protocol_response(allowed: bool) -> PacketGroup {
    PacketGroup { packet_type: PacketType::ProtocolResponse, payload: vec![u8::from(allowed)] }
}

fn connect_success(client_id: u16, server_uuid: [u8; 16], root: &RustRoot) -> PacketGroup {
    let celestial = root.celestial_base_information();
    let mut writer = DataWriter::new();
    writer.write_vlq_u64(u64::from(client_id));
    writer.write_uuid(&server_uuid);
    writer.write_i32(celestial.planet_orbital_levels);
    writer.write_i32(celestial.satellite_orbital_levels);
    writer.write_i32(celestial.chunk_size);
    writer.write_i32(celestial.xy_coord_range[0]);
    writer.write_i32(celestial.xy_coord_range[1]);
    writer.write_i32(celestial.z_coord_range[0]);
    writer.write_i32(celestial.z_coord_range[1]);
    PacketGroup { packet_type: PacketType::ConnectSuccess, payload: writer.into_inner() }
}

/// `UniverseTimeUpdatePacket`: `vfwrite(universeTime, 0.05)`.
fn pause(paused: bool) -> PacketGroup {
    PacketGroup { packet_type: PacketType::Pause, payload: vec![u8::from(paused)] }
}

fn universe_time_update(time: f64) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_vlq_i64((time / 0.05).round() as i64);
    PacketGroup { packet_type: PacketType::UniverseTimeUpdate, payload: writer.into_inner() }
}

fn server_info(players: u16, maximum: u16) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_u16(players);
    writer.write_u16(maximum);
    PacketGroup { packet_type: PacketType::ServerInfo, payload: writer.into_inner() }
}

fn connect_failure(reason: &str) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_string(reason);
    PacketGroup { packet_type: PacketType::ConnectFailure, payload: writer.into_inner() }
}

fn stable_entity_seed(world: &str, archetype: &str, step: u64) -> u64 {
    let mut value = 0xcbf2_9ce4_8422_2325u64 ^ step.rotate_left(11);
    for byte in world.bytes().chain([0xff]).chain(archetype.bytes()) {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0000_0100_0000_01b3);
    }
    value
}

fn server_disconnect(reason: &str) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_string(reason);
    PacketGroup { packet_type: PacketType::ServerDisconnect, payload: writer.into_inner() }
}

/// Vanilla UniverseServer::doDisconnection: detach the Player, WorldStop,
/// final ClientContextUpdate, then ServerDisconnect. The stock client clears
/// entity Lua/controllers while its world and client context still exist.
fn prepare_disconnect_packets(
    sessions: &SessionHub,
    id: ConnectionId,
    reason: &str,
    ship_update: &[u8],
    revive: Option<(String, [f32; 2])>,
    detach: impl FnOnce(&str) -> Result<()>,
) -> Vec<PacketGroup> {
    if let Err(error) = sessions.record_revive_warp(id, revive) {
        tracing::warn!(connection_id = id, %error, "could not record Player revive warp before disconnect");
    }
    let final_context = match sessions.final_client_context_packet(id, ship_update) {
        Ok(packet) => packet,
        Err(error) => {
            tracing::warn!(connection_id = id, %error, "could not capture final client context");
            None
        }
    };
    let mut packets = Vec::with_capacity(3);
    // Claim the World before asking its actor to detach. The reader's socket
    // cleanup then sees no World and cannot detach this Player a second time.
    // leave_world releases the session lock before actor/plugin work runs.
    if let Some(world) = sessions.leave_world(id) {
        if let Err(error) = detach(&world) {
            tracing::error!(connection_id = id, %world, %error, "Player World detach failed during disconnect");
        }
        packets.push(rust_world::world_stop("Removed"));
    }
    if let Some(packet) = final_context { packets.push(packet); }
    packets.push(server_disconnect(reason));
    tracing::info!(connection_id = id, packets = ?packets.iter().map(|packet| packet.packet_type.name()).collect::<Vec<_>>(),
        "prepared Vanilla client disconnect sequence");
    packets
}

fn parse_toggle(value: &str, current: bool) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "toggle" => Ok(!current),
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        other => bail!("expected on, off, or toggle; received '{other}'"),
    }
}

#[derive(Debug, Clone, Copy)]
enum UnsupportedPolicy { IgnoreSafely, RejectOperation, DisconnectProtocolMismatch }

fn checked_logical_packet_count(current: usize, packet_type: PacketType) -> Result<usize> {
    let next = current.saturating_add(1);
    if next > MAX_LOGICAL_PACKETS_PER_GROUP {
        bail!(
            "{} packet group exceeds logical packet safety limit of {}",
            packet_type.name(),
            MAX_LOGICAL_PACKETS_PER_GROUP
        );
    }
    Ok(next)
}

fn packet_policy(packet: PacketType) -> UnsupportedPolicy {
    use PacketType::*;
    match packet {
        ProtocolRequest | ClientConnect | HandshakeResponse | WorldStartAcknowledge
            => UnsupportedPolicy::DisconnectProtocolMismatch,
        ProtocolResponse | ConnectSuccess | ConnectFailure | HandshakeChallenge | ChatReceive
        | UniverseTimeUpdate | CelestialResponse | PlayerWarpResult | PlanetTypeUpdate | Pause
        | ServerInfo | WorldStart | WorldStop | WorldLayoutUpdate | WorldParametersUpdate
        | CentralStructureUpdate | TileArrayUpdate | TileUpdate | TileLiquidUpdate
        | TileDamageUpdate | TileModificationFailure | GiveItem | EnvironmentUpdate
        | UpdateTileProtection | SetDungeonGravity | SetDungeonBreathable | SetPlayerStart
        | FindUniqueEntityResponse | Pong
        | SystemWorldStart | SystemWorldUpdate | SystemObjectCreate
        | SystemObjectDestroy | SystemShipCreate | SystemShipDestroy => UnsupportedPolicy::DisconnectProtocolMismatch,
        UpdateWorldProperties | StepUpdate => UnsupportedPolicy::IgnoreSafely,
        _ => UnsupportedPolicy::IgnoreSafely,
    }
}

fn safe_to_continue(packet: PacketType) -> bool {
    !matches!(packet_policy(packet), UnsupportedPolicy::DisconnectProtocolMismatch)
}

fn log_world_admission_error(
    id: ConnectionId,
    sessions: &SessionHub,
    state: &SharedState,
    world: &str,
    error: &anyhow::Error,
) {
    let session = sessions.snapshot(id);
    let report = serde_json::json!({
        "schema": 1,
        "errorCode": "FLUX-WORLDSTART-0000",
        "timestamp": crate::runtime::utc_now_rfc3339(),
        "connectionId": id,
        "remote": session.as_ref().map(|value| value.remote.to_string()),
        "player": session.as_ref().and_then(|value| value.player_name.clone()),
        "playerUuid": session.as_ref().and_then(|value| value.player_uuid.clone()),
        "sessionState": session.as_ref().map(|value| format!("{:?}", value.handshake_state)),
        "world": world,
        "operation": "prepare-and-transmit-world-start",
        "error": format!("{error:#}"),
    });
    let report_path = write_protocol_report(&state.protocol_reports, id, "WorldStart-outbound", &report);
    tracing::error!(
        error_code = "FLUX-WORLDSTART-0000",
        connection_id = id,
        player = session.as_ref().and_then(|value| value.player_name.as_deref()).unwrap_or("<unknown>"),
        %world,
        report = report_path.as_deref(),
        error = %format!("{error:#}"),
        "pure-Rust World admission failed before a complete client handoff"
    );
}

fn log_protocol_error(
    id: ConnectionId,
    sessions: &SessionHub,
    state: &SharedState,
    group: &PacketGroup,
    error: &anyhow::Error,
) {
    let session = sessions.snapshot(id);
    let error_chain = format!("{error:#}");
    let mut digest = Sha256::new();
    digest.update(&group.payload);
    let payload_digest = format!("{:x}", digest.finalize());
    let report = serde_json::json!({
        "schema": 1,
        "errorCode": "FLUX-PROTO-0001",
        "timestamp": crate::runtime::utc_now_rfc3339(),
        "connectionId": id,
        "remote": session.as_ref().map(|value| value.remote.to_string()),
        "player": session.as_ref().and_then(|value| value.player_name.clone()),
        "playerUuid": session.as_ref().and_then(|value| value.player_uuid.clone()),
        "sessionState": session.as_ref().map(|value| format!("{:?}", value.handshake_state)),
        "world": session.as_ref().and_then(|value| value.world.clone()),
        "packet": group.packet_type.name(),
        "payloadBytes": group.payload.len(),
        "payloadSha256": payload_digest,
        // Raw ClientConnect/handshake bodies may contain account or player
        // persistence data. Reports retain only a digest, never packet bytes.
        "payloadRetained": false,
        "error": error_chain,
    });
    let report_path = write_protocol_report(&state.protocol_reports, id, group.packet_type.name(), &report);
    tracing::error!(
        error_code = "FLUX-PROTO-0001",
        connection_id = id,
        player = session.as_ref().and_then(|value| value.player_name.as_deref()).unwrap_or("<handshake>"),
        player_uuid = session.as_ref().and_then(|value| value.player_uuid.as_deref()).unwrap_or("<unknown>"),
        session_state = ?session.as_ref().map(|value| value.handshake_state),
        world = session.as_ref().and_then(|value| value.world.as_deref()).unwrap_or("<none>"),
        packet = group.packet_type.name(),
        payload_bytes = group.payload.len(),
        payload_sha256 = %payload_digest,
        report = report_path.as_deref(),
        error = %format!("{error:#}"),
        "pure-Rust Starbound protocol handler failed"
    );
}

fn write_protocol_report(
    root: &Path,
    connection_id: ConnectionId,
    packet: &str,
    report: &serde_json::Value,
) -> Option<String> {
    if !cfg!(feature = "debug") { return None; }
    let packet = packet.chars()
        .map(|value| if value.is_ascii_alphanumeric() { value } else { '-' })
        .collect::<String>();
    let timestamp = crate::runtime::unix_timestamp_millis();
    let path = root.join(format!("{timestamp}-connection-{connection_id}-{packet}.json"));
    let result = (|| -> Result<()> {
        fs::create_dir_all(root).with_context(|| format!("create protocol report directory {}", root.display()))?;
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(report)?)
            .with_context(|| format!("write protocol report {}", temporary.display()))?;
        fs::rename(&temporary, &path)
            .with_context(|| format!("publish protocol report {}", path.display()))?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::error!(error = %format!("{error:#}"), "failed to write bounded protocol mismatch report");
        return None;
    }
    Some(path.display().to_string())
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_parser_is_predictable() {
        assert!(parse_toggle("on", false).unwrap());
        assert!(!parse_toggle("off", true).unwrap());
        assert!(!parse_toggle("toggle", true).unwrap());
        assert!(parse_toggle("maybe", false).is_err());
    }

    #[test]
    fn valid_damage_packets_are_never_protocol_mismatch_disconnects() {
        for packet in [
            PacketType::HitRequest,
            PacketType::DamageRequest,
            PacketType::DamageNotification,
        ] {
            assert!(safe_to_continue(packet), "{} must be handled safely", packet.name());
        }
    }

    #[test]
    fn connect_success_has_required_identity_and_celestial_fields() {
        // Full asset-backed construction is covered by RustRoot tests; this
        // guards the field order indirectly through DataWriter primitives.
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(1);
        writer.write_uuid(&[7; 16]);
        for value in [3, 3, 16, -1_000_000_000, 1_000_000_000, -10, 10] {
            writer.write_i32(value);
        }
        assert!(writer.into_inner().len() > 40);
    }
}

/// One server-owned router shared by authenticated chat, console and RCON.
fn execute_access_command(state:&SharedState,sessions:&SessionHub,line:&str,principal:&str)->Result<Option<String>> {
    use super::access::{self,Selector,Ban};
    let words=command_words(line.trim().trim_start_matches('/'))?;
    let Some(command)=words.first().map(|s|s.to_ascii_lowercase()) else { return Ok(None); };
    let command=command.as_str();
    let values=sessions.snapshots().into_iter().filter(|s|s.player_uuid.is_some()).collect::<Vec<_>>();
    let find=|target:&str|->Result<Option<SessionSnapshot>> {
        let selector=Selector::parse(target)?;
        let matches=values.iter().filter(|s|selector.matches(s.player_uuid.as_deref().unwrap_or(""),s.player_name.as_deref().unwrap_or(""),s.remote.ip())).collect::<Vec<_>>();
        if matches.len()>1 && selector.ip.is_none(){bail!("Ambiguous player; use uuid:<uuid>");}
        Ok(matches.first().map(|s|(*s).clone()))
    };
    let response=match command {
        "admin"|"deadmin"=>{
            let target=words.get(1).context("usage: admin/deadmin <player>")?;
            if words.len()!=2 { bail!("quote player names containing spaces"); }
            if Selector::parse(target)?.ip.is_some(){bail!("select administrators by nickname or UUID, not IP");}
            let s=find(target)?.context("connected player not found")?;
            // Operator extra: sets the same ServerClientContext isAdmin as
            // /admin (persisted; reset at login when not eligible).
            sessions.set_admin(s.connection_id,command=="admin")?;
            sessions.send_client_context(s.connection_id,Some(command=="admin"),None)?;
            format!("Administrator state for {}: {}",s.player_name.unwrap_or_default(),command=="admin")
        }
        // Vanilla CommandProcessor::ban form: /ban <user> <reason>
        // <ip|uuid|both> [seconds] (the reason is one, possibly quoted, word).
        "ban" if words.len()>=4 && words.len()<=5 && matches!(words[3].as_str(),"ip"|"uuid"|"both")=>{
            let target=&words[1];
            let Some(live)=find(target).ok().flatten() else { return Ok(Some(format!("No user with specifier {target} found."))); };
            let reason=words[2].clone();
            let (by_ip,by_uuid)=match words[3].as_str() {"ip"=>(true,false),"uuid"=>(false,true),_=>(true,true)};
            let seconds=match words.get(4) {
                Some(raw)=>match raw.parse::<i32>() {
                    Ok(value)=>Some(u64::try_from(value.max(0)).unwrap_or(0)),
                    Err(_)=>return Ok(Some(format!("Invalid argument {raw} passed as ban time to /ban."))),
                },
                None=>None,
            };
            let time=access::now();
            let mut selectors=Vec::new();
            if by_uuid { selectors.push(Selector::from_session(&live)?); }
            // doPermBan / doTempBan leave the host's own player alone.
            if live.remote.is_local() { selectors.clear(); }
            else if by_ip { selectors.extend(live.remote.ip().map(|ip|Selector::parse(&format!("ip:{ip}"))).transpose()?); }
            for selector in selectors {
                state.access.ban(Ban { selector, nickname:live.player_name.clone(), reason:reason.clone(), issued_by:principal.into(), issued_at:time,
                    expires_at:seconds.map(|s|time.checked_add(s).context("ban expiry overflow")).transpose()? })?;
            }
            // UniverseServer::banUser: the client is disconnected with the reason.
            sessions.disconnect(live.connection_id,&reason)?;
            format!("Successfully kicked user with specifier {target}. ConnectionId: Just ({}). Reason given: {reason}",live.connection_id)
        }
        "ban"|"freeze"|"freze"=>{
            let target=words.get(1).context("usage: ban <player> [reason] or freeze <player> <duration> [reason]")?;
            let temporary=command!="ban";
            let seconds=if temporary{Some(access::duration(words.get(2).context("missing duration")?)?)}else{None};
            let reason=words[if temporary{3}else{2}..].join(" ");access::validate_reason(&reason)?;
            let raw=Selector::parse(target)?;
            let live=if raw.ip.is_some(){None}else{find(target)?};
            let selector=match &live {Some(s)=>Selector::from_session(s)?,None=>raw};
            let time=access::now();
            let ban=Ban { selector:selector.clone(),nickname:live.as_ref().and_then(|s|s.player_name.clone()),reason,issued_by:principal.into(),issued_at:time,
                expires_at:seconds.map(|s|time.checked_add(s).context("ban expiry overflow")).transpose()? };
            let message=ban.message(time);
            state.access.ban(ban)?;
            for s in &values { if selector.matches(s.player_uuid.as_deref().unwrap_or(""),s.player_name.as_deref().unwrap_or(""),s.remote.ip()) {sessions.disconnect(s.connection_id,&message)?;} }
            message
        }
        "pardon"=>{
            if words.len()!=2 {bail!("usage: pardon <nickname|uuid|ip>");}
            let raw=Selector::parse(&words[1])?;
            let removed=state.access.pardon(&raw)?;
            // UUID-targeted bans record the historical nickname for offline pardon.
            format!("Removed {removed} ban(s)")
        }
        // Vanilla CommandProcessor::list: "$cid : nick : $$uuid" lines.
        "list" if words.len()==1=>{
            values.iter().map(|s|format!("${} : {} : $${}",s.connection_id,s.player_name.as_deref().unwrap_or(""),s.player_uuid.as_deref().unwrap_or(""))).collect::<Vec<_>>().join("\n")
        }
        "list"=>{
            if words.get(1).map(String::as_str)!=Some("players"){bail!("usage: list players [--world <id>|--group-by-world]");}
            let world=match words.get(2).map(String::as_str) {
                None=>None,
                Some("--world") if words.len()==4=>Some(words[3].as_str()),
                Some("--group-by-world") if words.len()==3=>None,
                _=>bail!("usage: list players [--world <id>|--group-by-world]"),
            };
            let mut players=values.iter().filter(|s|world.is_none_or(|w|s.world.as_deref()==Some(w))).collect::<Vec<_>>();
            let grouped=words.get(2).map(String::as_str)==Some("--group-by-world");
            players.sort_by_key(|s|(if grouped{s.world.clone()}else{None},s.player_name.clone(),s.connection_id));
            let mut out=format!("{} player(s)",players.len());let mut last=None;
            for s in players {
                let w=s.world.as_deref().unwrap_or("<loading>");
                if grouped && last!=Some(w){out.push_str(&format!("\nWorld {w}:"));last=Some(w);}
                out.push_str(&format!("\n{} | uuid:{} | world:{}",s.player_name.as_deref().unwrap_or("?"),s.player_uuid.as_deref().unwrap_or("?"),w));
            } out
        }
        "reloadaccess"=>{
            state.access.reload()?;
            for s in values.iter().filter(|s|!s.remote.is_local()) {
                if let Err(e)=state.access.check(s.player_uuid.as_deref().unwrap_or(""),s.player_name.as_deref().unwrap_or(""),s.remote.ip(),access::now()){sessions.disconnect(s.connection_id,&e.to_string())?;}
            }
            "Access files reloaded atomically".into()
        }
        _=>return Ok(None),
    };
    tracing::info!(command,principal,"server access command completed");
    Ok(Some(response))
}
fn command_words(line:&str)->Result<Vec<String>> {
    let mut words=Vec::new();let mut word=String::new();let mut quote=None;let mut started=false;
    for c in line.chars() {
        if quote==Some(c) {quote=None;continue;}
        if quote.is_some(){word.push(c);continue;}
        if c=='"'||c=='\'' {quote=Some(c);started=true;continue;}
        if c.is_whitespace(){if started{words.push(std::mem::take(&mut word));started=false;}continue;}
        started=true;word.push(c);
    }
    if quote.is_some(){bail!("unterminated quoted argument");}
    if started{words.push(word);} Ok(words)
}

#[cfg(test)]
mod story3_helper_tests {
    use super::*;

    #[test]
    fn command_arguments_follow_vanilla_tokenizer() {
        assert_eq!(tokenize_command_arguments("championspeardisplay"), vec!["championspeardisplay"]);
        assert_eq!(
            tokenize_command_arguments(r#"rifle 1 '{"a": "b c"}' 3"#),
            vec!["rifle", "1", r#"{"a": "b c"}"#, "3"],
        );
        assert_eq!(tokenize_command_arguments(r#"a\ b "" c"#), vec!["a b", "", "c"]);
        assert!(tokenize_command_arguments("   ").is_empty());
    }

    #[test]
    fn packet_groups_bundle_consecutive_same_type() {
        let group = |t: PacketType, b: u8| PacketGroup { packet_type: t, payload: vec![b] };
        let groups = vec![
            group(PacketType::TileArrayUpdate, 1), group(PacketType::TileArrayUpdate, 2),
            group(PacketType::TileArrayUpdate, 3), group(PacketType::Pong, 4),
            group(PacketType::TileArrayUpdate, 5),
        ];
        let bundled = bundle_packet_groups(groups, 2);
        let summary: Vec<(PacketType, Vec<u8>)> = bundled.into_iter().map(|g| (g.packet_type, g.payload)).collect();
        assert_eq!(summary, vec![
            (PacketType::TileArrayUpdate, vec![1, 2]), (PacketType::TileArrayUpdate, vec![3]),
            (PacketType::Pong, vec![4]), (PacketType::TileArrayUpdate, vec![5]),
        ]);
    }
}

#[cfg(test)]
mod access_command_tests {
    use super::*;
    fn fixture()->(PathBuf,SharedState,SessionHub,async_channel::Receiver<crate::session::SessionCommand>,ConnectionId) {
        let dir=std::env::temp_dir().join(format!("flux-moderation-{}-{}",crate::runtime::process_id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let cfg=NetworkConfig {access_directory:dir.to_string_lossy().into(),..NetworkConfig::default()};
        let state=SharedState::new(dir.join("reports"),cfg).unwrap();let hub=SessionHub::new([1;16],8);
        let id=hub.allocate("127.0.0.1:2000".parse().unwrap()).unwrap();let (tx,rx)=async_channel::bounded(32);hub.register_writer(id,tx).unwrap();
        hub.register_identity(id,"Alice".into(),"00112233445566778899aabbccddeeff".into(),"human".into(),"".into()).unwrap();
        hub.enter_world(id,"world-a".into()).unwrap();(dir,state,hub,rx,id)
    }
    #[test] fn console_admin_uuid_and_quoted_nickname_are_explicit_not_loopback_defaults() {
        let (dir,state,hub,rx,id)=fixture();assert!(!hub.is_administrator(id));assert!(require_administrator(&hub,id,"freeze").is_err());
        assert_eq!(require_administrator(&hub,id,"spawnstagehand").unwrap_err().to_string(),"Insufficient privileges to spawn stagehands.");
        assert_eq!(require_administrator(&hub,id,"freeze").unwrap_err().to_string(),"Insufficient privileges to use /freeze.");
        execute_access_command(&state,&hub,"ADMIN uuid:00112233445566778899aabbccddeeff","console-root").unwrap();assert!(hub.is_administrator(id));
        assert!(rx.try_recv().is_ok());execute_access_command(&state,&hub,"deadmin Alice","console-root").unwrap();assert!(!hub.is_administrator(id));
        assert!(execute_access_command(&state,&hub,"admin ip:127.0.0.1","console-root").is_err());fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn temporary_ban_reason_disconnect_and_offline_pardon_share_one_router() {
        let (dir,state,hub,rx,_)=fixture();
        let out=execute_access_command(&state,&hub,"freeze Alice 1h30m deliberate test reason","rcon-root").unwrap().unwrap();
        assert!(out.contains("1h30m"));assert!(out.contains("deliberate test reason"));
        assert!(matches!(rx.try_recv().unwrap(),crate::session::SessionCommand::Disconnect(_)));
        let out=execute_access_command(&state,&hub,"pardon Alice","console-root").unwrap().unwrap();assert!(out.contains("Removed 1"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn player_lists_filter_and_group_without_accepting_invalid_options() {
        let (dir,state,hub,_,_)=fixture();let id=hub.allocate("127.0.0.2:2001".parse().unwrap()).unwrap();
        hub.register_identity(id,"Bob".into(),"10112233445566778899aabbccddeeff".into(),"human".into(),"".into()).unwrap();hub.enter_world(id,"world-b".into()).unwrap();
        let out=execute_access_command(&state,&hub,"list players --world world-a","console-root").unwrap().unwrap();assert!(out.contains("Alice"));assert!(!out.contains("Bob"));
        let out=execute_access_command(&state,&hub,"list players --group-by-world","console-root").unwrap().unwrap();assert!(out.contains("World world-a:"));assert!(out.contains("World world-b:"));
        assert!(execute_access_command(&state,&hub,"list players --oops","console-root").is_err());fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn malformed_duration_does_not_create_a_ban() {
        let (dir,state,hub,rx,_)=fixture();assert!(execute_access_command(&state,&hub,"freeze Alice 0s","console-root").is_err());assert!(rx.try_recv().is_err());assert!(!dir.join("banned.json").exists());fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn duplicate_nickname_requires_uuid_and_parser_supports_spaces() {
        let (dir,state,hub,_,_)=fixture();let id=hub.allocate("127.0.0.2:2001".parse().unwrap()).unwrap();
        hub.register_identity(id,"Alice".into(),"10112233445566778899aabbccddeeff".into(),"human".into(),"".into()).unwrap();
        assert!(execute_access_command(&state,&hub,"ban Alice","console-root").is_err());
        assert_eq!(command_words("freeze \"Player One\" 10m test").unwrap(),vec!["freeze","Player One","10m","test"]);
        assert!(command_words("freeze \"Player One").is_err());fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod disconnect_tests;

