//! Object wiring.
//!
//! Wire state lives on both ends: an input node lists the output nodes that
//! feed it and each output node lists the inputs it feeds. A connection names
//! the other Object by its root tile position plus a node index, exactly as
//! Vanilla's `WireConnection`.

use crate::network::protocol::data_stream::{DataReader, DataWriter};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// Bound on connections per node; Vanilla has none, but a hostile client
/// must not grow one Object's state without limit.
pub const MAX_CONNECTIONS_PER_NODE: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireConnection {
    pub entity_location: [i32; 2],
    pub node_index: u64,
}

impl WireConnection {
    /// `operator>>(DataStream&, WireConnection&)`: vi x, vi y, vu index.
    pub fn read(reader: &mut DataReader<'_>) -> Result<Self> {
        let x = i32::try_from(reader.read_vlq_i64()?)?;
        let y = i32::try_from(reader.read_vlq_i64()?)?;
        let node_index = reader.read_vlq_u64()?;
        Ok(Self { entity_location: [x, y], node_index })
    }

    pub fn write(&self, writer: &mut DataWriter) {
        writer.write_vlq_i64(i64::from(self.entity_location[0]));
        writer.write_vlq_i64(i64::from(self.entity_location[1]));
        writer.write_vlq_u64(self.node_index);
    }
}

/// `List<WireConnection>` as stored by `NetElementData`.
pub fn write_connection_list(writer: &mut DataWriter, connections: &[WireConnection]) {
    writer.write_vlq_u64(connections.len() as u64);
    for connection in connections { connection.write(writer); }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireDirection { Input, Output }

impl WireDirection {
    pub fn other(self) -> Self {
        match self { Self::Input => Self::Output, Self::Output => Self::Input }
    }
}

/// `WireNode`: direction (`int`, 4 bytes) and vu index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireNode {
    pub direction: WireDirection,
    pub node_index: u64,
}

impl WireNode {
    pub fn read(reader: &mut DataReader<'_>) -> Result<Self> {
        let direction = match reader.read_i32()? {
            0 => WireDirection::Input,
            1 => WireDirection::Output,
            other => bail!("unknown WireDirection {other}"),
        };
        Ok(Self { direction, node_index: reader.read_vlq_u64()? })
    }
}

/// One node as Vanilla stores it on disk (`inputWireNodes` /
/// `outputWireNodes`): its connections and its current state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireNodeState {
    #[serde(default)]
    pub connections: Vec<WireConnection>,
    #[serde(default)]
    pub state: bool,
}

/// `inputWireNodes` / `outputWireNodes` of an `Object::diskStore`:
/// `[{"connections": [[[x, y], node], ...], "state": bool}, ...]`.
pub fn nodes_from_vanilla(nodes: Option<&JsonValue>) -> Vec<WireNodeState> {
    let connection = |c: &JsonValue| {
        let location = c.get(0)?;
        Some(WireConnection {
            entity_location: [location.get(0)?.as_i64()? as i32, location.get(1)?.as_i64()? as i32],
            node_index: c.get(1)?.as_u64()?,
        })
    };
    nodes.and_then(JsonValue::as_array).into_iter().flatten().map(|node| WireNodeState {
        connections: node.get("connections").and_then(JsonValue::as_array).into_iter().flatten().filter_map(connection).collect(),
        state: node.get("state").and_then(JsonValue::as_bool).unwrap_or(false),
    }).collect()
}

/// See `nodes_from_vanilla`.
pub fn nodes_to_vanilla(nodes: &[WireNodeState]) -> JsonValue {
    nodes.iter().map(|node| serde_json::json!({
        "connections": node.connections.iter().map(|c| serde_json::json!([c.entity_location, c.node_index])).collect::<Vec<_>>(),
        "state": node.state,
    })).collect()
}

/// Whether two node lists connect to different places (states alone change
/// constantly and are written with the next flush).
pub fn connections_differ(a: &[WireNodeState], b: &[WireNodeState]) -> bool {
    a.len() != b.len() || a.iter().zip(b).any(|(a, b)| a.connections != b.connections)
}

/// `ConnectWirePacket`: output connection, then input connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectWire {
    pub output: WireConnection,
    pub input: WireConnection,
}

impl ConnectWire {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self { output: WireConnection::read(reader)?, input: WireConnection::read(reader)? })
    }
}

/// `DisconnectAllWiresPacket`: vi x, vi y, WireNode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisconnectAllWires {
    pub entity_position: [i32; 2],
    pub node: WireNode,
}

impl DisconnectAllWires {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let x = i32::try_from(reader.read_vlq_i64()?)?;
        let y = i32::try_from(reader.read_vlq_i64()?)?;
        Ok(Self { entity_position: [x, y], node: WireNode::read(reader)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_wire_round_trips_vanilla_layout() {
        let mut writer = DataWriter::new();
        WireConnection { entity_location: [-3, 700], node_index: 1 }.write(&mut writer);
        WireConnection { entity_location: [12, 5], node_index: 0 }.write(&mut writer);
        writer.write_vlq_i64(12);
        writer.write_vlq_i64(5);
        writer.write_i32(1);
        writer.write_vlq_u64(2);
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        let connect = ConnectWire::decode_from(&mut reader).unwrap();
        assert_eq!(connect.output.entity_location, [-3, 700]);
        assert_eq!(connect.input.node_index, 0);
        let disconnect = DisconnectAllWires::decode_from(&mut reader).unwrap();
        assert_eq!(disconnect.entity_position, [12, 5]);
        assert_eq!(disconnect.node.direction, WireDirection::Output);
        assert_eq!(disconnect.node.node_index, 2);
        assert!(reader.is_empty());
    }
}
