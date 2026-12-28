pub mod ai;
pub mod pathing;
pub mod physics;
pub mod projectile;
pub mod active_item;
pub mod actor_wire;
pub mod animator;
pub mod creature;
pub mod net_state;
pub mod npc;
pub mod quest_wire;
pub mod database;
pub mod environment;
pub mod model;
pub mod farming;
pub mod interaction;
pub mod mod_api;
pub mod movement;
pub mod object_runtime;
pub mod player_wire;
pub mod portrait;
pub mod client_wire;
pub mod client_spawn;
pub mod plant;
pub mod runtime;
pub mod spatial;
pub mod spawn;
pub mod stagehand;
pub mod vehicle;
pub mod status;
pub mod wire;

#[allow(unused_imports)]
pub use database::{EntityDatabaseReport, EntityDatabases, MonsterArchetype, NpcArchetype};

#[allow(unused_imports)]
pub use farming::{compile_farmable_state, FarmStage, FarmableAdvanceCandidate, FarmableConfigSpec, FarmableState, FarmableTreeTransition, PendingFarmableTree, random_alt, random_stage_duration};
#[allow(unused_imports)]
pub use interaction::{EntityInteractionAction, VanillaInteractAction};
#[allow(unused_imports)]
pub use mod_api::{EntityModApiDescriptor, EntityModCallback};
#[allow(unused_imports)]
pub use movement::{
    tick_drop_movement, ActorMovementProfile, MovementParameters,
    MovementRuntimeState, MovementTickResult, MovementTileCollision,
};
#[allow(unused_imports)]
pub use object_runtime::{BaseObjectRuntime, ObjectAnchor, ObjectAnimationRuntime};

#[allow(unused_imports)]
pub use model::{
    EntityActivity, EntityAuthority, EntityBody, EntityDamageResult, EntityHandle,
    EntityIdAllocator, EntityTransform, EntityVitals, ServerEntity, ServerEntityClass, ServerEntitySpec,
};
#[allow(unused_imports)]
pub use player_wire::PlayerWireIdentity;
#[allow(unused_imports)]
pub use plant::{break_pieces, pieces_spaces_and_roots, plant_damage_delta, plant_full_state, PlantDamageWire, plant_drop_bounds, plant_drop_store, PlantBreak, PlantPiece, PlantPieceKind,
    build_plant_authority, build_plant_wire_entity, build_stored_plant_wire_entity, BiomePlacementMode, BiomePlantDistribution, BiomePlantItem,
    PlantAuthority, PlantDatabase, PlantDatabaseReport, PlantPlacement, PlantWireEntity,
};
#[allow(unused_imports)]
pub use runtime::{
    ClientEntityInterest, EntityInterestDelta, EntityRuntimeStats, EntityTickReport,
    EntityWorldEvent, EntityWorldGrid, ServerEntityRuntime,
};
#[allow(unused_imports)]
pub use spawn::{SpawnArea, SpawnTypeDatabase, SpawnTypeDatabaseReport, SpawnTypeDefinition};
#[allow(unused_imports)]
pub use status::{
    ActiveUniqueEffect, EphemeralStatusEffect, PersistentStatusEffect, StatCollectionState,
    StatModifier, StatusControllerState, StatusEffectDatabase, StatusEffectDatabaseReport, StatusEffectDefinition,
};
#[allow(unused_imports)]
pub use wire::{actor_movement_delta, build_server_wire_entity, ServerWireEntity};

use crate::network::protocol::{data_stream::{DataReader, DataWriter}, PacketGroup, PacketType};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SERVER_CONNECTION_ID: u16 = 0;
const MAX_CLIENT_CONNECTION_ID: u16 = 32_767;
const ENTITY_ID_SPACE: i32 = 65_536;
const MAX_ENTITY_STORE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTITY_STATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTITY_UPDATE_COUNT: usize = 4_096;
const MAX_ENTITY_UPDATE_SET_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum EntityType {
    Plant = 0,
    Object = 1,
    Vehicle = 2,
    ItemDrop = 3,
    PlantDrop = 4,
    Projectile = 5,
    Stagehand = 6,
    Monster = 7,
    Npc = 8,
    Player = 9,
}

impl EntityType {
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Plant),
            1 => Ok(Self::Object),
            2 => Ok(Self::Vehicle),
            3 => Ok(Self::ItemDrop),
            4 => Ok(Self::PlantDrop),
            5 => Ok(Self::Projectile),
            6 => Ok(Self::Stagehand),
            7 => Ok(Self::Monster),
            8 => Ok(Self::Npc),
            9 => Ok(Self::Player),
            _ => bail!("unknown Starbound EntityType {value}"),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Plant => "plant",
            Self::Object => "object",
            Self::Vehicle => "vehicle",
            Self::ItemDrop => "itemDrop",
            Self::PlantDrop => "plantDrop",
            Self::Projectile => "projectile",
            Self::Stagehand => "stagehand",
            Self::Monster => "monster",
            Self::Npc => "npc",
            Self::Player => "player",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityCreate {
    pub entity_type: EntityType,
    pub store_data: Vec<u8>,
    pub first_net_state: Vec<u8>,
    pub entity_id: i32,
}

impl EntityCreate {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let entity_type = EntityType::from_u8(reader.read_u8()?)?;
        let store_data = reader.read_bytes_limited(MAX_ENTITY_STORE_BYTES).context("read entity store data")?;
        let first_net_state = reader.read_bytes_limited(MAX_ENTITY_STATE_BYTES).context("read entity first network state")?;
        let entity_id = i32::try_from(reader.read_vlq_i64()?)
            .context("entity id does not fit i32")?;
        Ok(Self { entity_type, store_data, first_net_state, entity_id })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> PacketGroup {
        let mut writer = DataWriter::new();
        writer.write_u8(self.entity_type as u8);
        writer.write_bytes(&self.store_data);
        writer.write_bytes(&self.first_net_state);
        writer.write_vlq_i64(i64::from(self.entity_id));
        PacketGroup { packet_type: PacketType::EntityCreate, payload: writer.into_inner() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityUpdateSet {
    pub for_connection: u16,
    pub deltas: BTreeMap<i32, Vec<u8>>,
}

impl EntityUpdateSet {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let for_connection = u16::try_from(reader.read_vlq_u64()?)
            .context("EntityUpdateSet connection id exceeds u16")?;
        let count = reader.read_length()?;
        if count > MAX_ENTITY_UPDATE_COUNT {
            bail!("unreasonable EntityUpdateSet count {count}");
        }
        let mut deltas = BTreeMap::new();
        let mut total_bytes = 0usize;
        for _ in 0..count {
            let entity_id = i32::try_from(reader.read_vlq_i64()?)
                .context("entity update id does not fit i32")?;
            let delta = reader.read_bytes_limited(MAX_ENTITY_STATE_BYTES)?;
            total_bytes = total_bytes.checked_add(delta.len()).context("entity update byte count overflow")?;
            if total_bytes > MAX_ENTITY_UPDATE_SET_BYTES {
                bail!("EntityUpdateSet exceeds aggregate safety limit: {total_bytes} > {MAX_ENTITY_UPDATE_SET_BYTES}");
            }
            if deltas.insert(entity_id, delta).is_some() {
                bail!("duplicate entity delta for id {entity_id}");
            }
        }
        Ok(Self { for_connection, deltas })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> PacketGroup {
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(u64::from(self.for_connection));
        writer.write_vlq_u64(self.deltas.len() as u64);
        for (entity_id, delta) in &self.deltas {
            writer.write_vlq_i64(i64::from(*entity_id));
            writer.write_bytes(delta);
        }
        PacketGroup { packet_type: PacketType::EntityUpdateSet, payload: writer.into_inner() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityDestroy {
    pub entity_id: i32,
    pub final_net_state: Vec<u8>,
    pub death: bool,
}

impl EntityDestroy {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let entity_id = i32::try_from(reader.read_vlq_i64()?)
            .context("destroyed entity id does not fit i32")?;
        let final_net_state = reader.read_bytes_limited(MAX_ENTITY_STATE_BYTES)?;
        let death = reader.read_bool()?;
        Ok(Self { entity_id, final_net_state, death })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> PacketGroup {
        let mut writer = DataWriter::new();
        writer.write_vlq_i64(i64::from(self.entity_id));
        writer.write_bytes(&self.final_net_state);
        writer.write_bool(self.death);
        PacketGroup { packet_type: PacketType::EntityDestroy, payload: writer.into_inner() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityArenaStats {
    pub entities: usize,
    pub players: usize,
    pub client_owned: usize,
    pub server_owned: usize,
    pub create_events: u64,
    pub update_events: u64,
    pub destroy_events: u64,
    pub rejected_events: u64,
    pub retained_store_bytes: usize,
    pub retained_state_bytes: usize,
    pub retained_delta_bytes: usize,
    pub retained_total_bytes: usize,
    pub pending_packet_clients: usize,
    pub pending_packets: usize,
    /// Logical queued payload bytes summed per client for backpressure.
    pub pending_packet_bytes: usize,
    /// Distinct shared PacketGroup allocations referenced by all client queues.
    pub pending_unique_packets: usize,
    /// Payload bytes retained once per distinct shared PacketGroup allocation.
    pub pending_unique_packet_bytes: usize,
}

#[derive(Debug, Clone)]
struct EntityRecord {
    /// `create` holds the entity's current state, not that of its creation.
    current_full_state: bool,
    owner: u16,
    create: EntityCreate,
    player_identity: Option<PlayerWireIdentity>,
    /// Vanilla Player `getTeam()`, decoded from its replicated team element.
    player_team: Option<crate::combat::EntityDamageTeam>,
    /// Vanilla `Player::aimPosition()`, from its replicated aim elements.
    player_aim: Option<[f32; 2]>,
    /// Self-contained current server-master snapshot suitable for a newly
    /// monitoring connection. Client-master deltas remain connection-relative
    /// and are never replayed as snapshots.
    current_delta: Option<Vec<u8>>,
    /// When set, the delta a newly monitoring client receives after
    /// EntityCreate (cumulative since the create baseline, without one-shot
    /// events), while `current_delta` is the incremental update for clients
    /// that already know the entity.
    join_delta: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct EntityBroadcast {
    pub recipients: Vec<u64>,
    pub packets: Vec<PacketGroup>,
}

/// Opaque but authoritative entity-wire registry.
///
/// This is the first migration stage: Flux validates entity ownership, retains
/// creation/store state, tracks lifecycle, and replicates exact Vanilla wire
/// bytes. Entity-specific health, inventory and physics decoders can replace
/// opaque state incrementally without changing the arena contract.
fn is_moving(entity_type: EntityType) -> bool { !matches!(entity_type, EntityType::Object | EntityType::Plant) }

#[derive(Default)]
pub struct EntityArena {
    entities: BTreeMap<i32, EntityRecord>,
    /// Of `entities`, all but Objects and Plants (which never move).
    moving: BTreeSet<i32>,
    by_connection: BTreeMap<u16, BTreeSet<i32>>,
    clients: BTreeSet<u64>,
    create_events: u64,
    update_events: u64,
    destroy_events: u64,
    rejected_events: u64,
    /// Bumped whenever an entity id is added or removed, so derived views
    /// (e.g. the gameplay Lua entity-type table) can be cached.
    membership_revision: u64,
}

impl EntityArena {
    pub fn membership_revision(&self) -> u64 { self.membership_revision }

    pub fn client_entity_ids(&self, connection_id: u64) -> Result<Vec<i32>> {
        let connection = connection_u16(connection_id)?;
        Ok(self.by_connection.get(&connection).map(|ids| ids.iter().copied().collect()).unwrap_or_default())
    }

    pub fn attach_client(&mut self, connection_id: u64) -> Result<EntityBroadcast> {
        let connection = connection_u16(connection_id)?;
        self.clients.insert(connection_id);
        let mut packets = Vec::new();
        for record in self.entities.values().filter(|record| {
            record.owner != connection && record.owner != SERVER_CONNECTION_ID
        }) {
            // Server-master entities enter through the per-client interest
            // window after WorldClientState is available.
            if record.create.entity_type == EntityType::Player && !record.current_full_state {
                // Changes relayed from now on would not fit the old state: the
                // new client would drop out of the World over a held item.
                tracing::warn!(entity_id = record.create.entity_id, connection_id, "current state of a player is not known; the new client will not see them");
                continue;
            }
            packets.push(record.create.encode());
        }
        Ok(EntityBroadcast { recipients: vec![connection_id], packets })
    }

    pub fn detach_client(&mut self, connection_id: u64) -> Result<EntityBroadcast> {
        let connection = connection_u16(connection_id)?;
        self.clients.remove(&connection_id);
        let ids = self.by_connection.remove(&connection).unwrap_or_default();
        let mut packets = Vec::new();
        for entity_id in ids {
            self.moving.remove(&entity_id);
            if self.entities.remove(&entity_id).is_some() {
                self.membership_revision = self.membership_revision.wrapping_add(1);
                self.destroy_events = self.destroy_events.saturating_add(1);
                packets.push(EntityDestroy { entity_id, final_net_state: Vec::new(), death: false }.encode());
            }
        }
        Ok(EntityBroadcast {
            recipients: self.other_clients(connection_id),
            packets,
        })
    }

    pub fn register_client_entity(
        &mut self,
        connection_id: u64,
        create: EntityCreate,
    ) -> Result<EntityBroadcast> {
        let connection = connection_u16(connection_id)?;
        if !entity_id_in_space(create.entity_id, connection) {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!(
                "entity {} is outside connection {} id space [{}, {}]",
                create.entity_id,
                connection,
                -(i32::from(connection) * ENTITY_ID_SPACE),
                -(i32::from(connection) * ENTITY_ID_SPACE) + ENTITY_ID_SPACE - 1,
            );
        }
        // Vanilla permits a client connection to own more than its Player:
        // projectiles and short-lived gameplay entities use the same negative
        // connection-local id space.  Flux only performs deep semantic Player
        // validation here; other client-master families are retained/routed as
        // opaque protocol entities until their dedicated authorities exist.
        // WorldServer: "received duplicate entity create packet from client,
        // deleting old entity" -- replace it instead of dropping the client.
        let mut packets = Vec::with_capacity(2);
        if self.entities.contains_key(&create.entity_id) {
            tracing::warn!(connection_id, entity_id = create.entity_id, "duplicate client entity create; replacing old entity");
            self.membership_revision = self.membership_revision.wrapping_add(1);
            self.entities.remove(&create.entity_id);
            self.moving.remove(&create.entity_id);
            self.destroy_events = self.destroy_events.saturating_add(1);
            packets.push(EntityDestroy { entity_id: create.entity_id, final_net_state: Vec::new(), death: false }.encode());
        }
        let player_identity = if create.entity_type == EntityType::Player {
            Some(PlayerWireIdentity::decode(&create.store_data)
                .context("decode client Player netStore identity")?)
        } else {
            None
        };
        let player_team = if create.entity_type == EntityType::Player {
            decode_team(&create.first_net_state)
        } else {
            None
        };
        let player_aim = if create.entity_type == EntityType::Player { merge_aim(None, &create.first_net_state) } else { None };
        self.by_connection.entry(connection).or_default().insert(create.entity_id);
        packets.push(create.encode());
        self.membership_revision = self.membership_revision.wrapping_add(1);
        if is_moving(create.entity_type) { self.moving.insert(create.entity_id); }
        self.entities.insert(create.entity_id, EntityRecord {
            current_full_state: true,
            owner: connection,
            create,
            player_identity,
            player_team,
            player_aim,
            current_delta: None,
            join_delta: None,
        });
        self.create_events = self.create_events.saturating_add(1);
        Ok(EntityBroadcast {
            recipients: self.other_clients(connection_id),
            packets,
        })
    }

    /// The state clients that enter from now on start with.
    pub fn set_client_full_state(&mut self, id: i32, full: Vec<u8>) -> Result<()> {
        let record = self.entities.get_mut(&id).context("full state of an unknown client entity")?;
        if record.owner == SERVER_CONNECTION_ID { bail!("client state for server-owned entity {id}"); }
        record.create.first_net_state = full;
        record.current_full_state = true;
        Ok(())
    }

    pub fn register_server_entity(&mut self, create: EntityCreate) -> Result<EntityBroadcast> {
        self.register_server_entity_with_snapshot(create, None)
    }

    pub fn register_server_entity_with_snapshot(
        &mut self,
        create: EntityCreate,
        current_delta: Option<Vec<u8>>,
    ) -> Result<EntityBroadcast> {
        if let Some(delta) = &current_delta {
            if delta.len() > MAX_ENTITY_STATE_BYTES {
                bail!(
                    "server entity current snapshot exceeds safety limit: {} > {}",
                    delta.len(),
                    MAX_ENTITY_STATE_BYTES
                );
            }
        }
        if !entity_id_in_space(create.entity_id, SERVER_CONNECTION_ID) {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!("server entity id {} must be positive", create.entity_id);
        }
        if create.entity_type == EntityType::Player {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!("Player entities remain client-master/server-validated");
        }
        if self.entities.contains_key(&create.entity_id) {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!("duplicate server entity create for id {}", create.entity_id);
        }
        let entity_id = create.entity_id;
        self.membership_revision = self.membership_revision.wrapping_add(1);
        if is_moving(create.entity_type) { self.moving.insert(entity_id); }
        self.entities.insert(entity_id, EntityRecord {
            current_full_state: false,
            owner: SERVER_CONNECTION_ID,
            create,
            player_identity: None,
            player_team: None,
            player_aim: None,
            current_delta,
            join_delta: None,
        });
        self.create_events = self.create_events.saturating_add(1);
        Ok(EntityBroadcast { recipients: Vec::new(), packets: Vec::new() })
    }

    /// Atomically retain a fresh full store for joins and an incremental delta
    /// for clients which observed the preceding tick. No historical delta log.
    pub fn clear_server_delta(&mut self, id:i32)->Result<()> {
        let record=self.entities.get_mut(&id).context("unknown server entity")?;
        if record.owner!=SERVER_CONNECTION_ID {bail!("cannot clear client-owned state");}
        record.current_delta=None;Ok(())
    }
    pub fn set_server_replication(&mut self, id: i32, full: Vec<u8>, delta: Option<Vec<u8>>) -> Result<()> {
        if full.len() > MAX_ENTITY_STATE_BYTES || delta.as_ref().is_some_and(|d|d.len()>MAX_ENTITY_STATE_BYTES) {
            bail!("server entity replication exceeds safety limit for {id}");
        }
        let record=self.entities.get_mut(&id).context("replication references unknown entity")?;
        if record.owner != SERVER_CONNECTION_ID { bail!("replication references client-owned entity {id}"); }
        record.create.first_net_state=full;
        record.current_full_state=true;
        record.current_delta=delta;
        Ok(())
    }

    /// Server-master update with a separate join snapshot (scripted Objects).
    pub fn set_server_update_with_join(&mut self, id: i32, update: Option<Vec<u8>>, join: Vec<u8>) -> Result<()> {
        if join.len() > MAX_ENTITY_STATE_BYTES || update.as_ref().is_some_and(|d| d.len() > MAX_ENTITY_STATE_BYTES) {
            bail!("server entity replication exceeds safety limit for {id}");
        }
        let record = self.entities.get_mut(&id).context("replication references unknown entity")?;
        if record.owner != SERVER_CONNECTION_ID { bail!("replication references client-owned entity {id}"); }
        if update.is_some() { record.current_delta = update; }
        record.join_delta = Some(join);
        Ok(())
    }

    pub fn apply_server_updates(&mut self, deltas: BTreeMap<i32, Vec<u8>>) -> Result<EntityBroadcast> {
        for (entity_id, delta) in &deltas {
            let Some(record) = self.entities.get_mut(entity_id) else {
                self.rejected_events = self.rejected_events.saturating_add(1);
                bail!("server update references unknown entity {entity_id}");
            };
            if record.owner != SERVER_CONNECTION_ID {
                self.rejected_events = self.rejected_events.saturating_add(1);
                bail!("server update references client-owned entity {entity_id}");
            }
            if delta.len() > MAX_ENTITY_STATE_BYTES {
                self.rejected_events = self.rejected_events.saturating_add(1);
                bail!("server entity snapshot exceeds safety limit for entity {entity_id}");
            }
            record.current_delta = Some(delta.clone());
        }
        self.update_events = self.update_events.saturating_add(1);
        Ok(EntityBroadcast { recipients: Vec::new(), packets: Vec::new() })
    }

    pub fn interest_broadcast(
        &self,
        connection_id: u64,
        delta: EntityInterestDelta,
    ) -> Result<EntityBroadcast> {
        let mut packets = Vec::with_capacity(delta.enters.len() + delta.leaves.len() + 1);
        let mut snapshots = BTreeMap::new();
        for handle in delta.enters {
            let record = self.entities.get(&handle.id.0)
                .with_context(|| format!("interest entered unknown entity {}", handle.id.0))?;
            if record.owner != SERVER_CONNECTION_ID {
                bail!("interest entered client-owned entity {}", handle.id.0);
            }
            packets.push(record.create.encode());
            if let Some(join) = &record.join_delta {
                snapshots.insert(handle.id.0, join.clone());
            } else if let Some(snapshot) = &record.current_delta {
                if !record.current_full_state && snapshot.as_slice() != record.create.first_net_state.as_slice() {
                    snapshots.insert(handle.id.0, snapshot.clone());
                }
            }
        }
        for handle in delta.updates {
            let record = self.entities.get(&handle.id.0)
                .with_context(|| format!("interest updated unknown entity {}", handle.id.0))?;
            if let Some(snapshot) = &record.current_delta {
                snapshots.insert(handle.id.0, snapshot.clone());
            }
        }
        if !snapshots.is_empty() {
            packets.push(EntityUpdateSet { for_connection: SERVER_CONNECTION_ID, deltas: snapshots }.encode());
        }
        for entity_id in delta.leaves {
            packets.push(EntityDestroy { entity_id: entity_id.0, final_net_state: Vec::new(), death: false }.encode());
        }
        Ok(EntityBroadcast { recipients: vec![connection_id], packets })
    }

    pub fn destroy_server_entity(&mut self, destroy: EntityDestroy) -> Result<EntityBroadcast> {
        let recipients = self.clients.iter().copied().collect();
        self.destroy_server_entity_for(recipients, destroy)
    }

    /// Remove a server-master entity and notify only clients that previously
    /// received its EntityCreate baseline through spatial interest.
    pub fn destroy_server_entity_for(
        &mut self,
        recipients: Vec<u64>,
        destroy: EntityDestroy,
    ) -> Result<EntityBroadcast> {
        let Some(record) = self.entities.get(&destroy.entity_id) else {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!("server destroy references unknown entity {}", destroy.entity_id);
        };
        if record.owner != SERVER_CONNECTION_ID {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!("server destroy references client-owned entity {}", destroy.entity_id);
        }
        self.membership_revision = self.membership_revision.wrapping_add(1);
        self.entities.remove(&destroy.entity_id);
        self.moving.remove(&destroy.entity_id);
        self.destroy_events = self.destroy_events.saturating_add(1);
        Ok(EntityBroadcast { recipients, packets: vec![destroy.encode()] })
    }

    pub fn apply_client_updates(
        &mut self,
        connection_id: u64,
        updates: EntityUpdateSet,
    ) -> Result<EntityBroadcast> {
        let connection = connection_u16(connection_id)?;
        if updates.for_connection != connection {
            self.rejected_events = self.rejected_events.saturating_add(1);
            bail!(
                "EntityUpdateSet claims connection {}, but arrived from {}",
                updates.for_connection,
                connection
            );
        }
        let mut filtered = BTreeMap::new();
        for (entity_id, delta) in updates.deltas {
            let Some(record) = self.entities.get_mut(&entity_id) else {
                // Vanilla iterates the entities owned by this connection and
                // reads only matching entries from the incoming map. Unknown
                // keys are therefore ignored rather than terminating the
                // entire Player update stream.
                continue;
            };
            if record.owner != connection {
                continue;
            }
            if record.create.entity_type == EntityType::Player {
                if let Some(team) = decode_team(&delta) { record.player_team = Some(team); }
                record.player_aim = merge_aim(record.player_aim, &delta);
            }
            if !delta.is_empty() { record.current_full_state = false; }
            filtered.insert(entity_id, delta);
            // The changes go on to the other clients at once. What they add up
            // to is kept by the entity's mirror (`client_wire::state`).
        }
        self.update_events = self.update_events.saturating_add(1);
        Ok(EntityBroadcast {
            recipients: self.other_clients(connection_id),
            packets: vec![EntityUpdateSet {
                for_connection: connection,
                deltas: filtered,
            }.encode()],
        })
    }

    pub fn destroy_client_entity(
        &mut self,
        connection_id: u64,
        destroy: EntityDestroy,
    ) -> Result<EntityBroadcast> {
        let connection = connection_u16(connection_id)?;
        // WorldServer ignores EntityDestroy for entities it does not have
        // (already removed, or created in a World the client just left).
        let Some(record) = self.entities.get(&destroy.entity_id) else {
            return Ok(EntityBroadcast { recipients: Vec::new(), packets: Vec::new() });
        };
        if record.owner != connection {
            // Not this client's entity: refuse it, but do not drop the client.
            self.rejected_events = self.rejected_events.saturating_add(1);
            tracing::warn!(connection, entity_id = destroy.entity_id, owner = record.owner, "client tried to destroy an entity it does not own");
            return Ok(EntityBroadcast { recipients: Vec::new(), packets: Vec::new() });
        }
        self.membership_revision = self.membership_revision.wrapping_add(1);
        self.entities.remove(&destroy.entity_id);
        self.moving.remove(&destroy.entity_id);
        if let Some(ids) = self.by_connection.get_mut(&connection) {
            ids.remove(&destroy.entity_id);
            if ids.is_empty() {
                self.by_connection.remove(&connection);
            }
        }
        self.destroy_events = self.destroy_events.saturating_add(1);
        Ok(EntityBroadcast {
            recipients: self.other_clients(connection_id),
            packets: vec![destroy.encode()],
        })
    }

    pub fn entity_type(&self, entity_id: i32) -> Option<EntityType> {
        self.entities.get(&entity_id).map(|record| record.create.entity_type)
    }

    pub fn entity_owner(&self, entity_id: i32) -> Option<u16> {
        self.entities.get(&entity_id).map(|record| record.owner)
    }

    pub fn entity_exists(&self, entity_id: i32) -> bool {
        self.entities.contains_key(&entity_id)
    }

    /// Stable read-only snapshot for gameplay Lua. This exposes identity/type
    /// only; position remains owned by the authoritative subsystem that actually
    /// knows it (native entity runtime or Player interest tracking).
    pub fn entity_types(&self) -> impl Iterator<Item = (i32, EntityType)> + '_ {
        self.entities.iter().map(|(id, record)| (*id, record.create.entity_type))
    }

    /// `entity_types` without Objects and Plants.
    pub fn moving_entity_types(&self) -> impl Iterator<Item = (i32, EntityType)> + '_ {
        self.moving.iter().filter_map(|id| Some((*id, self.entities.get(id)?.create.entity_type)))
    }

    pub fn entity_types_snapshot(&self) -> BTreeMap<i32, EntityType> {
        self.entities.iter().map(|(id, record)| (*id, record.create.entity_type)).collect()
    }

    pub fn player_damage_team(&self, entity_id: i32) -> Option<crate::combat::EntityDamageTeam> {
        self.entities.get(&entity_id)?.player_team
    }

    pub fn player_aim(&self, entity_id: i32) -> Option<[f32; 2]> {
        self.entities.get(&entity_id)?.player_aim
    }

    pub fn player_identity(&self, entity_id: i32) -> Option<&PlayerWireIdentity> {
        self.entities.get(&entity_id)?.player_identity.as_ref()
    }

    pub fn stats(&self) -> EntityArenaStats {
        let retained_store_bytes = self.entities.values().map(|record| record.create.store_data.len()).sum();
        let retained_state_bytes = self.entities.values().map(|record| {
            record.create.first_net_state.len()
                + record.current_delta.as_ref().map_or(0, |delta| delta.len())
        }).sum();
        let retained_delta_bytes = 0usize;
        EntityArenaStats {
            entities: self.entities.len(),
            players: self.entities.values().filter(|record| record.create.entity_type == EntityType::Player).count(),
            client_owned: self.entities.values().filter(|record| record.owner != SERVER_CONNECTION_ID).count(),
            server_owned: self.entities.values().filter(|record| record.owner == SERVER_CONNECTION_ID).count(),
            create_events: self.create_events,
            update_events: self.update_events,
            destroy_events: self.destroy_events,
            rejected_events: self.rejected_events,
            retained_store_bytes,
            retained_state_bytes,
            retained_delta_bytes,
            retained_total_bytes: retained_store_bytes
                .saturating_add(retained_state_bytes)
                .saturating_add(retained_delta_bytes),
            pending_packet_clients: 0,
            pending_packets: 0,
            pending_packet_bytes: 0,
            pending_unique_packets: 0,
            pending_unique_packet_bytes: 0,
        }
    }

    fn other_clients(&self, connection_id: u64) -> Vec<u64> {
        self.clients.iter().copied().filter(|id| *id != connection_id).collect()
    }
}

/// Player team from a NetElementTop state; undecodable data keeps the
/// previous value (the bytes are still forwarded verbatim).
fn decode_team(data: &[u8]) -> Option<crate::combat::EntityDamageTeam> {
    match crate::item::player_wire::decode_player_damage_team(data) {
        Ok(Some((team_type, team))) => crate::combat::EntityDamageTeam::from_wire(team_type, team).ok(),
        Ok(None) => None,
        Err(error) => {
            tracing::debug!(%error, "Player damage team not decodable from network state");
            None
        }
    }
}

/// The Player's aim after a state or delta; undecodable data keeps it.
fn merge_aim(previous: Option<[f32; 2]>, data: &[u8]) -> Option<[f32; 2]> {
    match crate::item::player_wire::decode_player_aim(data) {
        Ok([x, y]) => {
            let [px, py] = previous.unwrap_or([0.0, 0.0]);
            if x.is_none() && y.is_none() { previous } else { Some([x.unwrap_or(px), y.unwrap_or(py)]) }
        }
        Err(_) => previous,
    }
}

/// Vanilla `connectionForEntity`: the master
/// connection is a pure function of the entity id. Entity id 0 maps to
/// connection 1, as in Vanilla.
pub fn connection_for_entity(entity_id: i32) -> u16 {
    if entity_id > 0 {
        SERVER_CONNECTION_ID
    } else {
        u16::try_from((-(i64::from(entity_id)) - 1) / i64::from(ENTITY_ID_SPACE) + 1).unwrap_or(u16::MAX)
    }
}

pub fn entity_id_in_space(entity_id: i32, connection_id: u16) -> bool {
    if connection_id == SERVER_CONNECTION_ID {
        return entity_id > 0;
    }
    let begin = -(i32::from(connection_id) * ENTITY_ID_SPACE);
    let end = begin + ENTITY_ID_SPACE - 1;
    (begin..=end).contains(&entity_id)
}

fn connection_u16(connection_id: u64) -> Result<u16> {
    let connection = u16::try_from(connection_id)
        .context("connection id exceeds Starbound u16 range")?;
    if connection == SERVER_CONNECTION_ID {
        bail!("client connection id cannot be the server connection id");
    }
    if connection > MAX_CLIENT_CONNECTION_ID {
        bail!(
            "client connection id {connection} exceeds Vanilla maximum {MAX_CLIENT_CONNECTION_ID}"
        );
    }
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_client_entity_spaces_match_reference_formula() {
        assert!(entity_id_in_space(-65_536, 1));
        assert!(entity_id_in_space(-1, 1));
        assert!(!entity_id_in_space(-65_537, 1));
        assert!(entity_id_in_space(-131_072, 2));
        assert!(entity_id_in_space(-65_537, 2));
    }

    #[test]
    fn entity_create_round_trips() {
        let create = EntityCreate {
            entity_type: EntityType::Player,
            store_data: vec![1, 2, 3],
            first_net_state: vec![4, 5],
            entity_id: -1,
        };
        let packet = create.encode();
        assert_eq!(EntityCreate::decode(&packet.payload).unwrap().entity_id, -1);
    }
}

#[cfg(test)]
mod arena_tests {
    use super::*;

    fn player_store() -> Vec<u8> {
        let mut writer = DataWriter::new();
        writer.write_string("00112233445566778899aabbccddeeff");
        writer.write_string("test");
        writer.write_i32(0);
        writer.write_string("Zaray");
        writer.write_string("human");
        writer.write_u8(0);
        for value in ["hair", "1", "", "", "", "", "", "", "", "", "", "idle.1", "idle.1"] {
            writer.write_string(value);
        }
        for value in [0.0, 0.0, 0.0, 0.0] {
            writer.write_f32(value);
        }
        for value in [255, 255, 255, 255] {
            writer.write_u8(value);
        }
        writer.write_bool(false);
        writer.into_inner()
    }

    fn player(entity_id: i32) -> EntityCreate {
        EntityCreate {
            entity_type: EntityType::Player,
            store_data: player_store(),
            first_net_state: vec![4, 5],
            entity_id,
        }
    }

    #[test]
    fn entity_packets_round_trip_losslessly() {
        let create = player(-65_536);
        assert_eq!(EntityCreate::decode(&create.encode().payload).unwrap(), create);

        let updates = EntityUpdateSet {
            for_connection: 1,
            deltas: BTreeMap::from([(-65_536, vec![9, 8, 7])]),
        };
        assert_eq!(EntityUpdateSet::decode(&updates.encode().payload).unwrap(), updates);

        let destroy = EntityDestroy {
            entity_id: -65_536,
            final_net_state: vec![6, 5, 4],
            death: true,
        };
        assert_eq!(EntityDestroy::decode(&destroy.encode().payload).unwrap(), destroy);
    }

    #[test]
    fn arena_replicates_player_lifecycle_between_clients() {
        let mut arena = EntityArena::default();
        assert!(arena.attach_client(1).unwrap().packets.is_empty());
        assert!(arena.attach_client(2).unwrap().packets.is_empty());

        let create = arena.register_client_entity(1, player(-65_536)).unwrap();
        assert_eq!(create.recipients, vec![2]);
        assert_eq!(create.packets.len(), 1);
        assert_eq!(arena.entity_type(-65_536), Some(EntityType::Player));

        let updates = EntityUpdateSet {
            for_connection: 1,
            deltas: BTreeMap::from([(-65_536, vec![11, 12])]),
        };
        let update = arena.apply_client_updates(1, updates).unwrap();
        assert_eq!(update.recipients, vec![2]);
        assert_eq!(update.packets.len(), 1);

        // The state of its creation is outdated now.
        assert!(arena.attach_client(3).unwrap().packets.is_empty());
        arena.set_client_full_state(-65_536, vec![1, 11, 12]).unwrap();
        let replay = arena.attach_client(3).unwrap();
        assert_eq!(replay.recipients, vec![3]);
        assert_eq!(replay.packets.len(), 1);
        assert_eq!(EntityCreate::decode(&replay.packets[0].payload).unwrap().first_net_state, [1, 11, 12]);

        let destroy = arena
            .destroy_client_entity(
                1,
                EntityDestroy {
                    entity_id: -65_536,
                    final_net_state: Vec::new(),
                    death: false,
                },
            )
            .unwrap();
        assert_eq!(destroy.recipients, vec![2, 3]);
        assert!(!arena.entity_exists(-65_536));
    }

    #[test]
    fn arena_rejects_wrong_owner_but_keeps_non_player_client_lifecycle_opaque() {
        let mut arena = EntityArena::default();
        arena.attach_client(1).unwrap();
        arena.attach_client(2).unwrap();
        assert!(arena.register_client_entity(1, player(-131_072)).is_err());

        let projectile = EntityCreate {
            entity_type: EntityType::Projectile,
            store_data: vec![0xde, 0xad, 0xbe, 0xef],
            first_net_state: vec![1, 2, 3],
            entity_id: -65_535,
        };
        let create = arena.register_client_entity(1, projectile).unwrap();
        assert_eq!(create.recipients, vec![2]);
        assert_eq!(arena.entity_type(-65_535), Some(EntityType::Projectile));
        assert!(arena.player_identity(-65_535).is_none());

        let destroy = arena.destroy_client_entity(1, EntityDestroy {
            entity_id: -65_535,
            final_net_state: vec![4, 5],
            death: false,
        }).unwrap();
        assert_eq!(destroy.recipients, vec![2]);
        assert!(!arena.entity_exists(-65_535));
    }

    #[test]
    fn server_entities_enter_only_through_spatial_interest() {
        let mut arena = EntityArena::default();
        assert!(arena.attach_client(1).unwrap().packets.is_empty());

        let create = EntityCreate {
            entity_type: EntityType::Plant,
            store_data: vec![1, 2, 3],
            first_net_state: vec![4, 5, 6],
            entity_id: 1,
        };
        assert!(arena.register_server_entity(create).unwrap().packets.is_empty());
        assert!(arena.attach_client(2).unwrap().packets.is_empty());

        let broadcast = arena.interest_broadcast(1, EntityInterestDelta {
            enters: vec![EntityHandle { id: crate::game::EntityId(1), generation: 1 }],
            updates: Vec::new(),
            leaves: Vec::new(),
        }).unwrap();
        assert_eq!(broadcast.recipients, vec![1]);
        assert_eq!(broadcast.packets.len(), 1);
        assert_eq!(EntityCreate::decode(&broadcast.packets[0].payload).unwrap().entity_id, 1);
    }
    #[test]
    fn late_join_receives_current_full_state_without_historical_events() {
        let mut arena=EntityArena::default();
        arena.register_server_entity(EntityCreate {entity_type:EntityType::Monster,store_data:vec![0],first_net_state:vec![1,0],entity_id:1}).unwrap();
        arena.set_server_replication(1,vec![1,9],Some(vec![0,2,7,0])).unwrap();
        let handle=EntityHandle{id:crate::game::EntityId(1),generation:1};
        let enter=arena.interest_broadcast(2,EntityInterestDelta{enters:vec![handle],updates:vec![],leaves:vec![]}).unwrap();
        assert_eq!(enter.packets.len(),1);
        assert_eq!(EntityCreate::decode(&enter.packets[0].payload).unwrap().first_net_state,vec![1,9]);
        let update=arena.interest_broadcast(1,EntityInterestDelta{enters:vec![],updates:vec![handle],leaves:vec![]}).unwrap();
        assert_eq!(EntityUpdateSet::decode(&update.packets[0].payload).unwrap().deltas[&1],vec![0,2,7,0]);
        arena.clear_server_delta(1).unwrap();
        assert!(arena.interest_broadcast(1,EntityInterestDelta{enters:vec![],updates:vec![handle],leaves:vec![]}).unwrap().packets.is_empty());
    }

}

pub mod cell_spawn;
