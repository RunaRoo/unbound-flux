//! Direct semantic ports of Vanilla NetElement container encodings.
//!
//! Counterparts in Vanilla:
//! - `NetElementTop`
//! - `NetElementGroup`
//! - `NetElementContainers`
//!
//! These helpers intentionally decode Vanilla's `netStore` representation rather
//! than inventing entity-specific prefixes.  The first consumer is Object
//! placement, whose `m_parameters` field is a
//! `NetElementHashMap<String, Json>` and therefore is *not* a bare Json object.

use crate::network::protocol::data_stream::{DataReader, DataWriter};
use anyhow::{bail, Context, Result};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;

pub const MAX_NET_ELEMENT_CONTAINER_ITEMS: usize = 1_000_000;
pub const MAX_NET_ELEMENT_STRING_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapChangeKind {
    Set = 0,
    Remove = 1,
    Clear = 2,
}

impl MapChangeKind {
    fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Set),
            1 => Ok(Self::Remove),
            2 => Ok(Self::Clear),
            other => bail!("improper NetElementMap change code {other}"),
        }
    }
}

/// Read the full `netStore` state of `NetElementHashMap<String, Json>`.
///
/// Vanilla writes a VLQ change count followed by `Set`, `Remove`, or `Clear`
/// records. A normal full store contains only `Set` records, but pending
/// interpolated changes are also legal and are applied in order by Vanilla.
pub fn read_string_json_map(reader: &mut DataReader<'_>) -> Result<JsonValue> {
    let count = reader.read_length().context("read NetElementHashMap change count")?;
    if count > MAX_NET_ELEMENT_CONTAINER_ITEMS {
        bail!(
            "NetElementHashMap change count exceeds safety limit: {count} > {MAX_NET_ELEMENT_CONTAINER_ITEMS}"
        );
    }

    let mut values = JsonMap::new();
    for index in 0..count {
        match MapChangeKind::decode(
            reader
                .read_u8()
                .with_context(|| format!("read NetElementHashMap change {index} type"))?,
        )? {
            MapChangeKind::Set => {
                let key = read_limited_string(reader)
                    .with_context(|| format!("read NetElementHashMap change {index} key"))?;
                let value = reader
                    .read_json()
                    .with_context(|| format!("read NetElementHashMap change {index} value"))?;
                // Vanilla's HashMap::set replaces an existing key. Do not reject a
                // repeated Set record; apply changes in stream order.
                values.insert(key, value);
            }
            MapChangeKind::Remove => {
                let key = read_limited_string(reader)
                    .with_context(|| format!("read NetElementHashMap remove {index} key"))?;
                values.remove(&key);
            }
            MapChangeKind::Clear => values.clear(),
        }
    }
    Ok(JsonValue::Object(values))
}

/// Write the canonical full `netStore` state of
/// `NetElementHashMap<String, Json>`.
///
/// Vanilla's container iterates its map and emits one Set record per entry. Rust
/// uses the supplied iterator order. Callers that need byte-for-byte golden
/// output must provide the same key order as the recorded fixture.
pub fn write_string_json_map<'a>(
    writer: &mut DataWriter,
    values: impl IntoIterator<Item = (&'a str, &'a JsonValue)>,
) -> Result<()> {
    let values = values.into_iter().collect::<Vec<_>>();
    writer.write_vlq_u64(values.len() as u64);
    for (key, value) in values {
        writer.write_u8(MapChangeKind::Set as u8);
        writer.write_string(key);
        writer.write_json(value)?;
    }
    Ok(())
}

/// Read `NetElementData<Maybe<String>>::netStore`.
pub fn read_maybe_string(reader: &mut DataReader<'_>) -> Result<Option<String>> {
    if reader.read_bool().context("read Maybe<String> presence flag")? {
        Ok(Some(read_limited_string(reader)?))
    } else {
        Ok(None)
    }
}

/// Read the full state of a generic map while retaining stable ordering for
/// diagnostics and fixtures. This follows `NetElementMapWrapper::netLoad`.
pub fn read_string_map<T>(
    reader: &mut DataReader<'_>,
    mut read_value: impl FnMut(&mut DataReader<'_>) -> Result<T>,
) -> Result<BTreeMap<String, T>> {
    let count = reader.read_length().context("read NetElementMap change count")?;
    if count > MAX_NET_ELEMENT_CONTAINER_ITEMS {
        bail!("NetElementMap change count exceeds safety limit: {count}");
    }
    let mut values = BTreeMap::new();
    for index in 0..count {
        match MapChangeKind::decode(reader.read_u8()?)? {
            MapChangeKind::Set => {
                let key = read_limited_string(reader)
                    .with_context(|| format!("read NetElementMap change {index} key"))?;
                let value = read_value(reader)
                    .with_context(|| format!("read NetElementMap change {index} value"))?;
                values.insert(key, value);
            }
            MapChangeKind::Remove => {
                let key = read_limited_string(reader)
                    .with_context(|| format!("read NetElementMap remove {index} key"))?;
                values.remove(&key);
            }
            MapChangeKind::Clear => values.clear(),
        }
    }
    Ok(values)
}

fn read_limited_string(reader: &mut DataReader<'_>) -> Result<String> {
    let bytes = reader.read_bytes_limited(MAX_NET_ELEMENT_STRING_BYTES)?;
    String::from_utf8(bytes).context("invalid UTF-8 in NetElement String")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_hash_map_uses_change_records_not_bare_json() {
        let values = json!({"color": "default", "level": 3});
        let object = values.as_object().unwrap();
        let mut writer = DataWriter::new();
        write_string_json_map(
            &mut writer,
            object.iter().map(|(key, value)| (key.as_str(), value)),
        )
        .unwrap();
        let bytes = writer.into_inner();
        assert_ne!(bytes.first().copied(), Some(7)); // Json object type tag.

        let mut reader = DataReader::new(&bytes);
        assert_eq!(read_string_json_map(&mut reader).unwrap(), values);
        reader.finish().unwrap();
    }

    #[test]
    fn map_load_applies_clear_remove_and_repeated_set_in_order() {
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(6);
        writer.write_u8(0);
        writer.write_string("a");
        writer.write_json(&json!(1)).unwrap();
        writer.write_u8(0);
        writer.write_string("a");
        writer.write_json(&json!(2)).unwrap();
        writer.write_u8(0);
        writer.write_string("b");
        writer.write_json(&json!(3)).unwrap();
        writer.write_u8(1);
        writer.write_string("b");
        writer.write_u8(2);
        writer.write_u8(0);
        writer.write_string("final");
        writer.write_json(&json!(true)).unwrap();

        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        assert_eq!(read_string_json_map(&mut reader).unwrap(), json!({"final": true}));
        reader.finish().unwrap();
    }
}
