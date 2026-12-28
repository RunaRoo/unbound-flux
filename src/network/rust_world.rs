use crate::{
    game::{WorldGeometry, WORLD_SECTOR_SIZE},
    root::ItemDescriptor,
    network::protocol::{data_stream::DataWriter, PacketGroup, PacketType},
    world::w2::{sector::{CompactSector, DenseTile, LiquidState}, RustWorldClientSnapshot},
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use super::world_parameters::{preflight_template, ClientWorldParameters};

const EMPTY_MATERIAL: u16 = u16::MAX;
const NO_MOD: u16 = u16::MAX;
const EMPTY_LIQUID: u8 = 0;

pub fn startup_groups(
    snapshot: &RustWorldClientSnapshot,
    connection_id: u64,
    world_step: u64,
    local: bool,
) -> Result<Vec<PacketGroup>> {
    let client_id = u16::try_from(connection_id)
        .context("Starbound client connection id exceeds Vanilla u16 range")?;
    let mut groups = Vec::with_capacity(snapshot.sectors.len().saturating_add(3));
    groups.push(world_start(snapshot, client_id, local)?);
    groups.push(central_structure_update(snapshot)?);
    let geometry = WorldGeometry::new(snapshot.info.width, snapshot.info.height);
    for sector in &snapshot.sectors {
        groups.push(tile_array_update(sector, geometry)?);
    }
    groups.push(step_update(world_step));
    Ok(groups)
}

/// `local`: the host's own player, whose client then uses
/// `interpolationSettings.local`.
pub fn world_start(snapshot: &RustWorldClientSnapshot, client_id: u16, local: bool) -> Result<PacketGroup> {
    let info = &snapshot.info;
    let world_parameters = ClientWorldParameters::for_snapshot(snapshot).to_json()?;
    let celestial_parameters = snapshot
        .generation
        .as_ref()
        .map(|manifest| manifest.celestial_parameters.clone())
        .unwrap_or(JsonValue::Null);
    let sky_parameters = snapshot
        .generation
        .as_ref()
        .map(|manifest| manifest.sky_parameters.clone())
        .unwrap_or(JsonValue::Null);
    let region_data = snapshot
        .generation
        .as_ref()
        .map(|manifest| manifest.region_data.clone())
        .unwrap_or(JsonValue::Null);
    let seed = snapshot
        .generation
        .as_ref()
        .map(|manifest| manifest.seeds.root)
        .unwrap_or(0);
    let template = json!({
        "celestialParameters": celestial_parameters,
        "worldParameters": world_parameters,
        "skyParameters": sky_parameters,
        "seed": seed,
        "size": [info.width, info.height],
        // The stock client uses WorldLayout for biome environment, parallax,
        // music and transition semantics. TileArrayUpdate remains authoritative
        // for the actual server-owned terrain.
        "regionData": region_data,
        "customTerrainRegions": []
    });
    preflight_template(snapshot, &template).with_context(|| {
        format!("preflight Rust WorldStart for {}", info.world)
    })?;
    let properties = json!({
        "fluxRustWorld": true,
        "fluxWorldId": info.world,
        "fluxGeneration": info.generation,
        "fluxGeneratorContract": snapshot.generation.as_ref().map(|manifest| manifest.generator_contract.as_str()),
        "fluxTerrainHash": snapshot.generation.as_ref().map(|manifest| manifest.terrain_hash.as_str()),
        "worldName": snapshot.generation.as_ref().map(world_name),
        "fluxTopology": format!("{:?}", info.topology).to_ascii_lowercase()
    });
    // Late joiners receive the live kernel properties (scripts, commands,
    // client updates); they override the Flux defaults above.
    let mut properties = properties;
    if let Some(object) = properties.as_object_mut() {
        for (key, value) in snapshot.world_properties.iter() {
            object.insert(key.clone(), value.clone());
        }
    }

    let mut writer = DataWriter::new();
    writer.write_json(&template)?;
    writer.write_bytes(&initial_sky_state(snapshot)?);
    writer.write_bytes(&snapshot.weather_net_state); // ServerWeather full NetElement state.
    // playerStart (SpawnTargetPosition or the World spawn), playerRespawn.
    let start = snapshot.player_start.unwrap_or(info.spawn);
    writer.write_f32(start[0]);
    writer.write_f32(start[1]);
    writer.write_f32(info.spawn[0]);
    writer.write_f32(info.spawn[1]);
    writer.write_bool(info.respawn_in_world);
    writer.write_json(&properties)?;
    writer.write_vlq_u64(snapshot.dungeon_gravity.len() as u64);
    for (&dungeon_id, &gravity) in &snapshot.dungeon_gravity {
        writer.write_u16(dungeon_id);
        writer.write_f32(gravity);
    }
    writer.write_vlq_u64(snapshot.dungeon_breathable.len() as u64);
    for (&dungeon_id, &breathable) in &snapshot.dungeon_breathable {
        writer.write_u16(dungeon_id);
        writer.write_bool(breathable);
    }
    writer.write_vlq_u64(info.protected_dungeon_ids.len() as u64);
    for dungeon_id in &info.protected_dungeon_ids {
        writer.write_u16(*dungeon_id);
    }
    writer.write_u16(client_id);
    writer.write_bool(local); // localInterpolationMode
    Ok(PacketGroup { packet_type: PacketType::WorldStart, payload: writer.into_inner() })
}

/// WorldTemplate::determineWorldName: the celestial body's name, else the
/// floating dungeon's name, else "" (terrestrial/asteroid instance and ship
/// Worlds).
fn world_name(manifest: &crate::worldgen::WorldGenerationManifest) -> &str {
    if let Some(name) = manifest.celestial_parameters.get("name").and_then(JsonValue::as_str) {
        return name;
    }
    if manifest.client_world_parameters.get("type").and_then(JsonValue::as_str) == Some("FloatingDungeonWorldParameters") {
        return manifest.display_name.as_str();
    }
    ""
}

fn initial_sky_state(snapshot: &RustWorldClientSnapshot) -> Result<Vec<u8>> {
    if let Some(state) = &snapshot.sky_net_state { return Ok(state.clone()); }
    // `Sky` is a ten-element NetElementTopGroup. Initial state must be a full
    // store (leading true), otherwise the client keeps constructor state and
    // never runs the group's load callback. SkyParameters remain asset-derived
    // JSON; the client renders the actual sky using its own packed assets.
    let sky_json = snapshot
        .generation
        .as_ref()
        .map(|manifest| manifest.sky_parameters.clone())
        .unwrap_or_else(|| {
            json!({
                "seed": 0,
                "skyType": "barren",
                "ambientLightLevel": [190, 205, 235]
            })
        });
    // WorldServer::setOrbitalSky: ship Worlds keep default SkyParameters
    // but the Sky type is Orbital.
    let orbital = snapshot.info.world.starts_with("ClientShipWorld:");
    let sky_type = if orbital { 3 } else { match sky_json
        .get("skyType")
        .and_then(JsonValue::as_str)
        .unwrap_or("barren")
        .to_ascii_lowercase()
        .as_str()
    {
        "barren" => 0,
        "atmospheric" => 1,
        "atmosphereless" => 2,
        "orbital" => 3,
        "warp" => 4,
        "space" => 5,
        other => bail!("unsupported SkyType '{other}' in generated World manifest"),
    } };
    let mut sky_parameters = DataWriter::new();
    sky_parameters.write_json(&sky_json)?;

    let mut writer = DataWriter::new();
    writer.write_bool(true); // full NetElementTop state
    writer.write_bytes(&sky_parameters.into_inner());
    writer.write_vlq_i64(sky_type);
    writer.write_f64(snapshot.info.epoch_time);
    writer.write_vlq_u64(0); // FlyingType::None
    writer.write_bool(false); // enter hyperspace
    writer.write_bool(false); // start in warp
    writer.write_f32(0.0);
    writer.write_f32(0.0); // world movement offset
    writer.write_f32(0.0);
    writer.write_f32(0.0); // star movement offset
    writer.write_vlq_i64(0); // WarpPhase::Maintain
    writer.write_f32(0.0); // flying timer
    Ok(writer.into_inner())
}

/// `CentralStructureUpdatePacket(m_centralStructure.store())`, sent after
/// every WorldStart (an empty structure for Worlds without one).
pub fn central_structure_update(snapshot: &RustWorldClientSnapshot) -> Result<PacketGroup> {
    let structure = snapshot.generation.as_ref().map(|m| m.central_structure.clone())
        .filter(|s| !s.is_null()).unwrap_or_else(crate::worldgen::empty_structure_store);
    let mut writer = DataWriter::new();
    writer.write_json(&structure)?;
    Ok(PacketGroup { packet_type: PacketType::CentralStructureUpdate, payload: writer.into_inner() })
}

pub fn world_stop(reason: &str) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_string(reason);
    PacketGroup { packet_type: PacketType::WorldStop, payload: writer.into_inner() }
}

pub fn set_dungeon_gravity(dungeon_id: u16, gravity: Option<f32>) -> Result<PacketGroup> {
    if gravity.is_some_and(|value| !value.is_finite()) {
        bail!("SetDungeonGravity requires a finite gravity value");
    }
    let mut writer = DataWriter::new();
    writer.write_u16(dungeon_id);
    writer.write_bool(gravity.is_some());
    if let Some(gravity) = gravity {
        writer.write_f32(gravity);
    }
    Ok(PacketGroup { packet_type: PacketType::SetDungeonGravity, payload: writer.into_inner() })
}

/// `SetPlayerStartPacket(playerStart, respawnInWorld)`.
/// WorldParametersUpdatePacket: `netStoreVisitableWorldParameters` bytes.
pub fn world_parameters_update(store: &[u8]) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_bytes(store);
    PacketGroup { packet_type: PacketType::WorldParametersUpdate, payload: writer.into_inner() }
}

/// WorldLayoutUpdatePacket: the WorldLayout store (`WorldLayout::toJson`).
pub fn world_layout_update(layout: JsonValue) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    writer.write_json(&layout)?;
    Ok(PacketGroup { packet_type: PacketType::WorldLayoutUpdate, payload: writer.into_inner() })
}

pub fn set_player_start(position: [f32; 2], respawn_in_world: bool) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_f32(position[0]);
    writer.write_f32(position[1]);
    writer.write_bool(respawn_in_world);
    PacketGroup { packet_type: PacketType::SetPlayerStart, payload: writer.into_inner() }
}

pub fn set_dungeon_breathable(dungeon_id: u16, breathable: Option<bool>) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_u16(dungeon_id);
    writer.write_bool(breathable.is_some());
    if let Some(breathable) = breathable {
        writer.write_bool(breathable);
    }
    PacketGroup { packet_type: PacketType::SetDungeonBreathable, payload: writer.into_inner() }
}

pub fn tile_array_update(sector: &CompactSector, geometry: WorldGeometry) -> Result<PacketGroup> {
    sector.validate()?;
    let (origin, size) = geometry.sector_region(sector.position)?;
    let mut writer = DataWriter::new();
    writer.write_vlq_i64(i64::from(origin.x));
    writer.write_vlq_i64(i64::from(origin.y));
    writer.write_vlq_u64(u64::from(size.x));
    writer.write_vlq_u64(u64::from(size.y));
    // MultiArray serialisation is y-major, then x-major. CompactSector keeps a
    // fixed 32x32 row-major backing store even when the final World sector is
    // clipped, so index using the fixed stride while omitting its invalid tail.
    for y in 0..size.y as usize {
        for x in 0..size.x as usize {
            let index = y * WORLD_SECTOR_SIZE as usize + x;
            let tile = sector.tiles[index];
            let liquid = sparse_liquid(sector, index as u16);
            write_net_tile_public(&mut writer, tile, liquid)?;
        }
    }
    Ok(PacketGroup { packet_type: PacketType::TileArrayUpdate, payload: writer.into_inner() })
}

pub fn step_update(step: u64) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_vlq_u64(step);
    PacketGroup { packet_type: PacketType::StepUpdate, payload: writer.into_inner() }
}

/// Vanilla `EnvironmentUpdatePacket`: sky delta then weather delta. Flux Sky
/// remains stable during this milestone, so weather updates carry a blank Sky
/// delta and a full ServerWeather state. Full state is legal for any
/// `NetElementTop::readNetState` call and avoids maintaining a second NetVersion
/// implementation merely for five small weather fields.
/// `EnvironmentUpdatePacket` with a (full) Sky state and no weather change.
pub fn environment_sky_update(sky_state: &[u8]) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_bytes(sky_state);
    writer.write_bytes(&[]);
    PacketGroup { packet_type: PacketType::EnvironmentUpdate, payload: writer.into_inner() }
}

pub fn environment_weather_update(weather_state: &[u8]) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_bytes(&[]);
    writer.write_bytes(weather_state);
    PacketGroup { packet_type: PacketType::EnvironmentUpdate, payload: writer.into_inner() }
}

pub fn pong() -> PacketGroup {
    PacketGroup { packet_type: PacketType::Pong, payload: vec![0] }
}

pub fn give_item(descriptor: &ItemDescriptor) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    descriptor.write(&mut writer)?;
    Ok(PacketGroup { packet_type: PacketType::GiveItem, payload: writer.into_inner() })
}

/// Update the stock `ClientContext::isAdmin` NetElement.
///
/// `ServerClientContext` registers admin as group element 2, therefore its
/// one-based delta index is 3. The packet body contains the three ByteArrays
/// written by `ServerClientContext::writeUpdate`: RPC, ship chunks and the
/// NetElementTop delta.
pub fn client_context_admin_update(administrator: bool) -> PacketGroup {
    client_context_update(Some(administrator), None)
}

/// `ClientContextUpdate` carrying `m_isAdminNetState` (element 3),
/// `m_teamNetState` (element 4) and/or `m_shipUpgrades` (element 5). The
/// stock client calls `Player::setTeam(clientContext->team())` and
/// `Player::setShipUpgrades(clientContext->shipUpgrades())` on every update,
/// so team and ship upgrades must be sent whenever any update is: their
/// client-side defaults (null team, level 0 ship) would otherwise overwrite
/// the Player's real values (Vanilla always sends the full context first).
pub fn client_context_update(
    administrator: Option<bool>,
    team: Option<crate::combat::EntityDamageTeam>,
) -> PacketGroup {
    client_context_update_full(administrator, team, None, &[])
}

/// `ServerClientContext::writeUpdate` with a `JsonRpc::send` payload.
pub fn client_context_update_with_rpc(
    administrator: Option<bool>,
    team: Option<crate::combat::EntityDamageTeam>,
    rpc: &[u8],
) -> PacketGroup {
    client_context_update_full(administrator, team, None, rpc)
}

/// `ServerClientContext::writeUpdate`: RPC, ship chunk update and the
/// NetElementTop delta of the elements given.
pub fn client_context_update_full(
    administrator: Option<bool>,
    team: Option<crate::combat::EntityDamageTeam>,
    ship_upgrades: Option<&crate::network::protocol::packets::ShipUpgrades>,
    rpc: &[u8],
) -> PacketGroup {
    client_context_update_nav(administrator, team, ship_upgrades, None, rpc)
}

/// The ClientContext navigation elements: `m_orbitWarpActionNetState`
/// (element 1), `m_playerWorldIdNetState` (2) and `m_shipCoordinate` (6).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextNavigation {
    pub orbit: Option<crate::network::warp::OrbitWarp>,
    /// Printed WorldId ("" = none).
    pub player_world: String,
    pub ship_coordinate: crate::worldgen::celestial_master::CelestialCoord,
}

pub fn client_context_update_nav(
    administrator: Option<bool>,
    team: Option<crate::combat::EntityDamageTeam>,
    ship_upgrades: Option<&crate::network::protocol::packets::ShipUpgrades>,
    navigation: Option<&ContextNavigation>,
    rpc: &[u8],
) -> PacketGroup {
    client_context_update_ship(administrator, team, ship_upgrades, navigation, rpc, &[])
}

/// The full `ServerClientContext::writeUpdate`, with a serialized ship
/// chunks update (`vanilla_storage::encode_chunks_update`, empty for none).
pub fn client_context_update_ship(
    administrator: Option<bool>,
    team: Option<crate::combat::EntityDamageTeam>,
    ship_upgrades: Option<&crate::network::protocol::packets::ShipUpgrades>,
    navigation: Option<&ContextNavigation>,
    rpc: &[u8],
    ship_chunks: &[u8],
) -> PacketGroup {
    let mut net_group = DataWriter::new();
    net_group.write_bool(false); // NetElementTop delta, not full store
    if let Some(navigation) = navigation {
        net_group.write_vlq_u64(1); // m_orbitWarpActionNetState
        crate::network::warp::write_orbit_warp_action(&mut net_group, navigation.orbit.as_ref());
        net_group.write_vlq_u64(2); // m_playerWorldIdNetState
        if crate::network::warp::write_world_id(&mut net_group, &navigation.player_world).is_err() {
            net_group.write_u8(0);
        }
    }
    if let Some(administrator) = administrator {
        net_group.write_vlq_u64(3); // m_isAdminNetState
        net_group.write_bool(administrator);
    }
    if let Some(team) = team {
        net_group.write_vlq_u64(4); // m_teamNetState
        team.write(&mut net_group);
    }
    if let Some(upgrades) = ship_upgrades {
        net_group.write_vlq_u64(5); // m_shipUpgrades
        upgrades.write(&mut net_group);
    }
    if let Some(navigation) = navigation {
        net_group.write_vlq_u64(6); // m_shipCoordinate
        navigation.ship_coordinate.write(&mut net_group);
    }
    net_group.write_vlq_u64(0); // group terminator

    let mut update = DataWriter::new();
    update.write_bytes(rpc); // JsonRpc update
    update.write_bytes(ship_chunks); // ship chunk update
    update.write_bytes(&net_group.into_inner());

    let mut packet = DataWriter::new();
    packet.write_bytes(&update.into_inner());
    PacketGroup { packet_type: PacketType::ClientContextUpdate, payload: packet.into_inner() }
}

/// `CentralStructureUpdatePacket` for a structure store.
pub fn central_structure_store_update(store: &serde_json::Value) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    writer.write_json(store)?;
    Ok(PacketGroup { packet_type: PacketType::CentralStructureUpdate, payload: writer.into_inner() })
}

fn sparse_liquid(sector: &CompactSector, index: u16) -> Option<LiquidState> {
    sector
        .liquids
        .binary_search_by_key(&index, |entry| entry.index)
        .ok()
        .map(|position| sector.liquids[position].value)
}

pub(crate) fn write_net_tile_public(
    writer: &mut DataWriter,
    tile: DenseTile,
    liquid: Option<LiquidState>,
) -> Result<()> {
    write_material(
        writer,
        tile.background_material,
        tile.background_hue,
        tile.background_color,
        tile.background_mod,
        tile.background_mod_hue,
    );
    write_material(
        writer,
        tile.foreground_material,
        tile.foreground_hue,
        tile.foreground_color,
        tile.foreground_mod,
        tile.foreground_mod_hue,
    );
    writer.write_u8(tile.collision);
    writer.write_u8(tile.block_biome);
    writer.write_u8(tile.environment_biome);
    match liquid.filter(|state| state.liquid_id != EMPTY_LIQUID && state.level > 0.0) {
        Some(liquid) => {
            if !liquid.level.is_finite() {
                bail!("non-finite liquid level in sector {:?}", tile);
            }
            writer.write_u8(liquid.liquid_id);
            // Vanilla floatToByte(level, true) truncates after clamping.
            writer.write_u8((liquid.level.clamp(0.0, 1.0) * 255.0) as u8);
        }
        None => writer.write_u8(EMPTY_LIQUID),
    }
    writer.write_vlq_u64(u64::from(tile.dungeon_id));
    Ok(())
}

fn write_material(
    writer: &mut DataWriter,
    material: u16,
    hue: u8,
    color: u8,
    material_mod: u16,
    mod_hue: u8,
) {
    if material == EMPTY_MATERIAL {
        writer.write_u16(0);
        return;
    }
    writer.write_u16(material);
    writer.write_u8(hue);
    writer.write_u8(color);
    if material_mod == NO_MOD {
        writer.write_u16(0);
    } else {
        writer.write_u16(material_mod);
        writer.write_u8(mod_hue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        game::SectorPos,
        network::protocol::data_stream::DataReader,
        world::w2::sector::CompactSector,
    };

    #[test]
    fn empty_net_tile_preserves_no_dungeon_sentinel() {
        let mut writer = DataWriter::new();
        write_net_tile_public(&mut writer, DenseTile::default(), None).unwrap();
        assert_eq!(writer.into_inner(), [0, 0, 0, 0, 1, 0, 0, 0, 0x83, 0xff, 0x7f]);
    }

    #[test]
    fn initial_sky_state_is_a_full_non_empty_net_state() {
        let snapshot = RustWorldClientSnapshot {
            info: crate::world::w2::WorldInfo {
                world: "InstanceWorld:test:-:-".into(),
                backend: crate::world::w2::WorldBackend::Rust,
                actor_loaded: false,
                generation: 1,
                width: 128,
                height: 128,
                topology: crate::world::w2::WorldTopology::Cyclic,
                protected_dungeon_ids: Vec::new(),
                spawn: [64.5, 64.0],
                respawn_in_world: true,
                clock_scale: 1.0,
                epoch_time: 0.0,
                loaded_sectors: Vec::new(),
                persisted_sectors: 0,
            },
            primary_biome: "garden".into(),
            generation: None,
            weather_net_state: Vec::new(),
            sky_net_state: None,
            world_properties: Default::default(),
            dungeon_gravity: std::collections::BTreeMap::new(),
            dungeon_breathable: std::collections::BTreeMap::new(),
            sectors: Vec::new(),
            player_start: None,
        };
        let state = initial_sky_state(&snapshot).unwrap();
        assert_eq!(state.first(), Some(&1));
        assert!(state.len() > 16);
    }

    #[test]
    fn admin_context_update_matches_vanilla_nested_byte_arrays() {
        let packet = client_context_admin_update(true);
        assert_eq!(packet.packet_type, PacketType::ClientContextUpdate);

        let mut packet_reader = DataReader::new(&packet.payload);
        let update = packet_reader.read_bytes().unwrap();
        packet_reader.finish().unwrap();

        let mut update_reader = DataReader::new(&update);
        assert!(update_reader.read_bytes().unwrap().is_empty());
        assert!(update_reader.read_bytes().unwrap().is_empty());
        let net_state = update_reader.read_bytes().unwrap();
        update_reader.finish().unwrap();

        let mut net_reader = DataReader::new(&net_state);
        assert!(!net_reader.read_bool().unwrap());
        assert_eq!(net_reader.read_vlq_u64().unwrap(), 3);
        assert!(net_reader.read_bool().unwrap());
        assert_eq!(net_reader.read_vlq_u64().unwrap(), 0);
        net_reader.finish().unwrap();
    }

    #[test]
    fn tile_array_uses_sector_coordinates() {
        let sector = CompactSector::new(SectorPos::new(2, 3));
        let packet = tile_array_update(&sector, WorldGeometry::new(128, 128)).unwrap();
        assert_eq!(packet.packet_type, PacketType::TileArrayUpdate);
        assert!(!packet.payload.is_empty());
    }

    #[test]
    fn cyclic_edge_sector_does_not_overwrite_world_origin() {
        let sector = CompactSector::new(SectorPos::new(93, 62));
        let packet = tile_array_update(&sector, WorldGeometry::new(3000, 2000)).unwrap();
        let mut reader = DataReader::new(&packet.payload);
        assert_eq!(reader.read_vlq_i64().unwrap(), 2976);
        assert_eq!(reader.read_vlq_i64().unwrap(), 1984);
        assert_eq!(reader.read_vlq_u64().unwrap(), 24);
        assert_eq!(reader.read_vlq_u64().unwrap(), 16);
    }
}

/// `JsonRpc::receive` on the server side of a client `ClientContextUpdate`
/// (`ServerClientContext` handlers). Returns the `JsonRpc::send` reply
/// (empty when nothing is pending).
pub fn handle_client_context_rpc(rpc: &[u8], mut handler: impl FnMut(&str, &serde_json::Value) -> Option<serde_json::Value>) -> Result<Vec<u8>> {
    use serde_json::json;
    if rpc.is_empty() { return Ok(Vec::new()); }
    let mut reader = crate::network::protocol::data_stream::DataReader::new(rpc);
    let inbound = reader.read_json_array()?;
    let mut pending = Vec::new();
    for request in inbound.as_array().into_iter().flatten() {
        // Responses to server-invoked RPCs: the server invokes none yet.
        if request.get("command").and_then(serde_json::Value::as_str) != Some("request") { continue; }
        let id = request.get("id").cloned().unwrap_or(serde_json::Value::Null);
        let name = request.get("handler").and_then(serde_json::Value::as_str).unwrap_or("");
        let arguments = request.get("arguments").cloned().unwrap_or(serde_json::Value::Null);
        match handler(name, &arguments) {
            Some(result) => pending.push(json!({"command": "response", "id": id, "result": result})),
            None => {
                // ship.* handlers arrive with ships (stage 6); the client does
                // not wait on them, so a fail reply is harmless meanwhile.
                if name.starts_with("ship.") { tracing::debug!(handler = name, "client RPC deferred until ships"); }
                else { tracing::error!(handler = name, "Exception while handling variant rpc request handler call. Unknown handler"); }
                pending.push(json!({"command": "fail", "id": id}));
            }
        }
    }
    if pending.is_empty() { return Ok(Vec::new()); }
    let mut writer = DataWriter::new();
    writer.write_json_array(&pending)?;
    Ok(writer.into_inner())
}
