//! Vanilla `Warping` DataStream forms used by `PlayerWarp` /
//! `PlayerWarpResult`: WorldId, SpawnTarget and WarpAction (MVariants with a
//! one-byte type index, 0 = empty).

use crate::game::{InstanceWorldId, WorldId};
use crate::network::protocol::data_stream::{DataReader, DataWriter};
use crate::network::protocol::{PacketGroup, PacketType};
use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum SpawnTarget {
    None,
    UniqueEntity(String),
    Position([f32; 2]),
    X(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpAlias { Return, OrbitedWorld, OwnShip }

#[derive(Debug, Clone, PartialEq)]
pub enum WarpAction {
    /// `world` is the printed WorldId ("" = Nowhere: the current world).
    ToWorld { world: String, target: SpawnTarget },
    ToPlayer([u8; 16]),
    Alias(WarpAlias),
}

fn hex(uuid: &[u8; 16]) -> String { uuid.iter().map(|b| format!("{b:02x}")).collect() }

fn read_world_id(r: &mut DataReader<'_>) -> Result<String> {
    Ok(match r.read_u8()? {
        0 => String::new(),
        1 => {
            let (x, y, z) = (r.read_i32()?, r.read_i32()?, r.read_i32()?);
            let (planet, satellite) = (r.read_i32()?, r.read_i32()?);
            // CelestialCoordinate operator<<: system, planet or satellite form.
            if planet == 0 { format!("CelestialWorld:{x}:{y}:{z}") }
            else if satellite == 0 { format!("CelestialWorld:{x}:{y}:{z}:{planet}") }
            else { format!("CelestialWorld:{x}:{y}:{z}:{planet}:{satellite}") }
        }
        2 => format!("ClientShipWorld:{}", hex(&r.read_uuid()?)),
        3 => {
            let instance = r.read_string()?;
            let uuid = if r.read_bool()? { Some(hex(&r.read_uuid()?)) } else { None };
            let level = if r.read_bool()? { Some(r.read_f32()?) } else { None };
            WorldId::Instance(InstanceWorldId { instance, uuid_hex: uuid, level }).to_string()
        }
        other => bail!("invalid WorldId variant {other}"),
    })
}

fn read_spawn_target(r: &mut DataReader<'_>) -> Result<SpawnTarget> {
    Ok(match r.read_u8()? {
        0 => SpawnTarget::None,
        1 => SpawnTarget::UniqueEntity(r.read_string()?),
        2 => SpawnTarget::Position([r.read_f32()?, r.read_f32()?]),
        3 => SpawnTarget::X(r.read_f32()?),
        other => bail!("invalid SpawnTarget variant {other}"),
    })
}

fn uuid_bytes(hex: &str) -> Result<[u8; 16]> {
    let mut out = [0u8; 16];
    if hex.len() != 32 { bail!("invalid uuid '{hex}'"); }
    for (i, byte) in out.iter_mut().enumerate() { *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?; }
    Ok(out)
}

/// `operator<<(DataStream&, WorldId)` for a printed WorldId ("" = Nowhere).
pub fn write_world_id(w: &mut DataWriter, world: &str) -> Result<()> {
    match WorldId::parse(world)? {
        WorldId::Nowhere => w.write_u8(0),
        WorldId::Celestial(_) => {
            let c = crate::worldgen::celestial_master::CelestialCoord::parse(world.split_once(':').map_or("", |p| p.1))?;
            w.write_u8(1);
            c.write(w);
        }
        WorldId::ClientShip { uuid_hex } => { w.write_u8(2); w.write_raw(&uuid_bytes(&uuid_hex)?); }
        WorldId::Instance(id) => {
            w.write_u8(3);
            w.write_string(&id.instance);
            match &id.uuid_hex { Some(u) => { w.write_bool(true); w.write_raw(&uuid_bytes(u)?); } None => w.write_bool(false) }
            match id.level { Some(l) => { w.write_bool(true); w.write_f32(l); } None => w.write_bool(false) }
        }
    }
    Ok(())
}

/// `clientWarpAction` of a ship: WarpToWorld(world, SpawnTargetX when
/// deploying onto an asteroid field) with its WarpMode (1 BeamOnly,
/// 2 DeployOnly, 3 BeamOrDeploy). `world` is a printed WorldId.
#[derive(Debug, Clone, PartialEq)]
pub struct OrbitWarp {
    pub world: String,
    pub x: Option<f32>,
    pub mode: u8,
}

impl OrbitWarp {
    /// A ship orbiting a celestial body (BeamOrDeploy).
    pub fn orbiting(coordinate: crate::worldgen::celestial_master::CelestialCoord) -> Self {
        Self { world: format!("CelestialWorld:{coordinate}"), x: None, mode: 3 }
    }
}

/// `Maybe<pair<WarpAction, WarpMode>>` (ClientContext orbitWarpAction).
pub fn write_orbit_warp_action(w: &mut DataWriter, warp: Option<&OrbitWarp>) {
    let Some(warp) = warp else { w.write_bool(false); return; };
    let mut body = DataWriter::new();
    body.write_u8(1); // WarpToWorld
    if write_world_id(&mut body, &warp.world).is_err() { w.write_bool(false); return; }
    match warp.x {
        Some(x) => { body.write_u8(3); body.write_f32(x); } // SpawnTargetX
        None => body.write_u8(0),
    }
    body.write_u8(warp.mode);
    w.write_bool(true);
    w.write_raw(&body.into_inner());
}

/// `WarpAction` plus its raw bytes (echoed back in PlayerWarpResult).
pub fn read_warp_action(r: &mut DataReader<'_>) -> Result<(WarpAction, Vec<u8>)> {
    let start = r.position();
    let bytes_start = r.remaining();
    let action = match r.read_u8()? {
        1 => WarpAction::ToWorld { world: read_world_id(r)?, target: read_spawn_target(r)? },
        2 => WarpAction::ToPlayer(r.read_uuid()?),
        3 => WarpAction::Alias(match r.read_i32()? {
            0 => WarpAlias::Return,
            1 => WarpAlias::OrbitedWorld,
            2 => WarpAlias::OwnShip,
            other => bail!("invalid WarpAlias {other}"),
        }),
        other => bail!("invalid WarpAction variant {other}"),
    };
    let consumed = bytes_start - r.remaining();
    let raw = r.slice(start, consumed).to_vec();
    Ok((action, raw))
}

/// `PlayerWarpResultPacket(success, warpAction, warpActionInvalid)`.
pub fn player_warp_result(success: bool, raw_action: &[u8], invalid: bool) -> PacketGroup {
    let mut w = DataWriter::new();
    w.write_bool(success);
    w.write_raw(raw_action);
    w.write_bool(invalid);
    PacketGroup { packet_type: PacketType::PlayerWarpResult, payload: w.into_inner() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_instance_warp_with_unique_target() {
        let mut w = DataWriter::new();
        w.write_u8(1); w.write_u8(3); w.write_string("outpost"); w.write_bool(false); w.write_bool(false);
        w.write_u8(1); w.write_string("arkteleporter");
        w.write_bool(false); // deploy
        let bytes = w.into_inner();
        let mut r = DataReader::new(&bytes);
        let (action, raw) = read_warp_action(&mut r).unwrap();
        assert_eq!(action, WarpAction::ToWorld { world: "InstanceWorld:outpost:-:-".into(),
            target: SpawnTarget::UniqueEntity("arkteleporter".into()) });
        assert_eq!(raw.len(), bytes.len() - 1);
        assert!(!r.read_bool().unwrap());
    }
}
