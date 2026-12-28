//! Stock Object placement wire decoding.
//!
//! A client places an Object by sending `SpawnEntity(Object, netStore,
//! firstNetState)`.  Flux validates the immutable Object name/parameters and
//! decodes the stable prefix using the exact NetElement types registered by
//! `Object`. Client SpawnEntity bytes are pre-`Object::init()` input:
//! Flux canonicalizes the spatial prefix that Vanilla Master init changes
//! (materialSpaces / direction / orientation) and retains later opaque
//! NetElements verbatim so modded trailing state remains compatible.
//!
//! Counterparts in Vanilla:
//! - `Object::Object` NetElement registration order
//! - `NetElementHashMap<String, Json>::netStore`
//! - `NetElementData<Maybe<String>>::netStore`

use crate::{
    assets::star_json::star_json_eq,
    network::protocol::{
        data_stream::{DataReader, DataWriter},
        net_element::{read_maybe_string, read_string_json_map},
    },
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::sync::Arc;

const MAX_OBJECT_NAME_BYTES: usize = 64 * 1024;
const MAX_MATERIAL_SPACES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSpawnStore {
    pub object_name: Arc<str>,
    pub parameters: JsonValue,
}

impl ObjectSpawnStore {
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(data);
        let object_name = read_limited_string(&mut reader, MAX_OBJECT_NAME_BYTES)
            .context("read Object netStore name")?;
        if object_name.trim().is_empty() {
            bail!("Object netStore name is empty");
        }
        let parameters = reader.read_json().context("read Object netStore parameters")?;
        if !parameters.is_object() {
            bail!("Object netStore parameters must be a JSON object");
        }
        reader.finish()?;
        Ok(Self { object_name: Arc::from(object_name), parameters })
    }

    pub fn descriptor(&self) -> Result<ItemDescriptor> {
        ItemDescriptor::new(self.object_name.as_ref(), 1, self.parameters.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectInitialHeader {
    pub parameters: JsonValue,
    pub unique_id: Option<Arc<str>>,
    pub interactive: bool,
    pub material_spaces: Vec<([i32; 2], u16)>,
    pub tile_position: [i32; 2],
    /// Object m_direction (Direction::Left = 0, Right = 1).
    pub direction: u8,
    /// Object m_health. Retained for validation/diagnostics; base Object
    /// authority currently derives configured health from the ObjectConfig.
    pub health: f32,
    /// Object m_orientationIndexNetState / NetElementSize. Zero on the
    /// wire means NPos; non-zero stores index + 1.
    pub orientation_index: Option<usize>,
    /// Byte offset immediately before the material-space NetElement. Used to
    /// preserve the client's exact parameter/uniqueId/interactive encoding
    /// while replacing the server-initialized spatial prefix.
    #[serde(skip)]
    pub material_spaces_offset: usize,
    /// Byte offset immediately after orientationIndex. All later Object and
    /// subtype NetElements remain opaque and are retained verbatim.
    #[serde(skip)]
    pub trailing_offset: usize,
}

impl ObjectInitialHeader {
    /// Decode the stable prefix of Object's initial NetElement state.
    /// Trailing Object/Container elements are intentionally left opaque.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(data);
        if !reader.read_bool().context("read Object NetElement full-state flag")? {
            bail!("SpawnEntity Object first network state is a delta, not a full state");
        }
        // Object registers `m_parameters` first. It is a
        // NetElementHashMap<String, Json>, whose full state is a sequence of
        // map change records, not a generic Json object.
        let parameters = read_string_json_map(&mut reader)
            .context("read Object parameters NetElementHashMap")?;
        let unique_id = read_maybe_string(&mut reader)
            .context("read Object uniqueId NetElementData<Maybe<String>>")?
            .map(Arc::from);
        let interactive = reader.read_bool().context("read Object interactive NetElement")?;
        let material_spaces_offset = reader.position();
        let material_count = reader.read_length().context("read Object material-space count")?;
        if material_count > MAX_MATERIAL_SPACES {
            bail!("Object material-space count exceeds safety limit: {material_count} > {MAX_MATERIAL_SPACES}");
        }
        let mut material_spaces = Vec::with_capacity(material_count);
        for index in 0..material_count {
            let x = reader.read_i32().with_context(|| format!("read Object materialSpaces[{index}].x"))?;
            let y = reader.read_i32().with_context(|| format!("read Object materialSpaces[{index}].y"))?;
            let material = reader.read_u16().with_context(|| format!("read Object materialSpaces[{index}].material"))?;
            material_spaces.push(([x, y], material));
        }
        let x = i32::try_from(reader.read_vlq_i64().context("read Object xTilePosition")?)
            .context("Object xTilePosition does not fit i32")?;
        let y = i32::try_from(reader.read_vlq_i64().context("read Object yTilePosition")?)
            .context("Object yTilePosition does not fit i32")?;
        let direction = reader.read_u8().context("read Object direction NetElementEnum")?;
        if direction > 1 { bail!("Object direction enum is outside Vanilla Direction: {direction}"); }
        let health = reader.read_f32().context("read Object health NetElementFloat")?;
        if !health.is_finite() { bail!("Object health must be finite"); }
        let orientation_wire = reader.read_vlq_u64().context("read Object orientationIndex NetElementSize")?;
        let orientation_index = if orientation_wire == 0 {
            None
        } else {
            Some(usize::try_from(orientation_wire - 1).context("Object orientationIndex exceeds usize")?)
        };
        let trailing_offset = reader.position();
        Ok(Self {
            parameters,
            unique_id,
            interactive,
            material_spaces,
            tile_position: [x, y],
            direction,
            health,
            orientation_index,
            material_spaces_offset,
            trailing_offset,
        })
    }

    /// Overwrite the `interactive` NetElementBool in a full initial state that
    /// shares this header's prefix (the original or an
    /// `authoritative_first_net_state` rewrite). Vanilla
    /// `ContainerObject::init(World, Master)` sets it to true before
    /// `Object::init`, so a stock client's `false` must not be replicated.
    pub fn set_interactive(&self, state: &mut [u8], interactive: bool) -> Result<()> {
        let index = self.material_spaces_offset.checked_sub(1).context("Object interactive offset is invalid")?;
        let byte = state.get_mut(index).context("Object interactive offset is outside the state")?;
        if *byte > 1 { bail!("Object interactive NetElementBool has invalid value {byte}"); }
        *byte = u8::from(interactive);
        Ok(())
    }

    /// Rebuild the portion of Object's full initial NetElement state that
    /// `Object::init()` changes on the Vanilla server. `netStore()` remains
    /// untouched; this is the server-side `writeNetState(0)` baseline used for
    /// EntityCreate / late join replication.
    pub fn authoritative_first_net_state(
        &self,
        original: &[u8],
        material_spaces: &[([i32; 2], u16)],
        direction: u8,
        orientation_index: usize,
    ) -> Result<Vec<u8>> {
        if direction > 1 { bail!("Object authoritative direction enum is outside Vanilla Direction: {direction}"); }
        if self.material_spaces_offset > self.trailing_offset || self.trailing_offset > original.len() {
            bail!("Object initial-state rewrite offsets are invalid");
        }
        let mut output = original[..self.material_spaces_offset].to_vec();
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(material_spaces.len() as u64);
        for (position, material) in material_spaces {
            writer.write_i32(position[0]);
            writer.write_i32(position[1]);
            writer.write_u16(*material);
        }
        writer.write_vlq_i64(i64::from(self.tile_position[0]));
        writer.write_vlq_i64(i64::from(self.tile_position[1]));
        writer.write_u8(direction);
        writer.write_f32(self.health);
        writer.write_vlq_u64(u64::try_from(orientation_index).context("Object orientation index exceeds u64")?.saturating_add(1));
        output.extend_from_slice(&writer.into_inner());
        output.extend_from_slice(&original[self.trailing_offset..]);
        Ok(output)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedObjectPlacement {
    pub store: ObjectSpawnStore,
    pub initial: ObjectInitialHeader,
}

impl ValidatedObjectPlacement {
    pub fn decode(store_data: &[u8], first_net_state: &[u8]) -> Result<Self> {
        let store = ObjectSpawnStore::decode(store_data)?;
        let initial = ObjectInitialHeader::decode(first_net_state)?;
        if !star_json_eq(&initial.parameters, &store.parameters) {
            bail!("Object netStore parameters do not match first NetElement parameters");
        }
        Ok(Self { store, initial })
    }
}

fn read_limited_string(reader: &mut DataReader<'_>, maximum: usize) -> Result<String> {
    let bytes = reader.read_bytes_limited(maximum)?;
    String::from_utf8(bytes).context("invalid UTF-8 in Object wire string")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataWriter;
    use serde_json::json;

    #[test]
    fn decodes_object_store_and_stable_initial_prefix() {
        let mut store = DataWriter::new();
        store.write_string("woodencrate1");
        store.write_json(&json!({"color": "default"})).unwrap();

        let mut state = DataWriter::new();
        state.write_bool(true);
        let color = json!("default");
        crate::network::protocol::net_element::write_string_json_map(
            &mut state,
            [("color", &color)],
        ).unwrap();
        state.write_bool(false);
        state.write_bool(true);
        state.write_vlq_u64(1);
        state.write_i32(0);
        state.write_i32(0);
        state.write_u16(1);
        state.write_vlq_i64(42);
        state.write_vlq_i64(17);
        state.write_u8(1); // Direction::Right
        state.write_f32(1.0); // health
        state.write_vlq_u64(1); // orientation index 0 + 1
        // Opaque trailing Object NetElements are allowed.
        state.write_u8(0xaa);

        let placement = ValidatedObjectPlacement::decode(&store.into_inner(), &state.into_inner()).unwrap();
        assert_eq!(placement.store.object_name.as_ref(), "woodencrate1");
        assert_eq!(placement.initial.tile_position, [42, 17]);
        assert!(placement.initial.interactive);
        assert_eq!(placement.initial.direction, 1);
        assert_eq!(placement.initial.orientation_index, Some(0));
    }

    #[test]
    fn authoritative_first_state_rewrites_only_server_initialized_spatial_prefix() {
        let color = json!("default");
        let mut state = DataWriter::new();
        state.write_bool(true);
        crate::network::protocol::net_element::write_string_json_map(&mut state, [("color", &color)]).unwrap();
        state.write_bool(false); // uniqueId absent
        state.write_bool(false); // interactive
        state.write_vlq_u64(0); // client materialSpaces empty before Object::init
        state.write_vlq_i64(9);
        state.write_vlq_i64(10);
        state.write_u8(0);
        state.write_f32(1.0);
        state.write_vlq_u64(0); // NetElementSize NPos
        state.write_u8(0xaa);
        state.write_u8(0xbb);
        let original = state.into_inner();
        let header = ObjectInitialHeader::decode(&original).unwrap();
        assert_eq!(header.orientation_index, None);
        let rewritten = header.authoritative_first_net_state(
            &original,
            &[([0, 0], 5), ([1, 0], 5)],
            1,
            3,
        ).unwrap();
        let decoded = ObjectInitialHeader::decode(&rewritten).unwrap();
        assert_eq!(decoded.tile_position, [9, 10]);
        assert_eq!(decoded.direction, 1);
        assert_eq!(decoded.orientation_index, Some(3));
        assert_eq!(decoded.material_spaces, vec![([0, 0], 5), ([1, 0], 5)]);
        assert_eq!(&rewritten[decoded.trailing_offset..], &[0xaa, 0xbb]);
    }

}
