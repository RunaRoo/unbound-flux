use crate::assets::{star_json::starbound_wire_json_int, vanilla_map::vanilla_string_map_indices};
use anyhow::{bail, Context, Result};
use serde_json::{Map, Number, Value};
use std::io::{Read, Seek, SeekFrom, Write};

const MAX_DATASTREAM_STRING_BYTES: usize = 64 * 1024 * 1024;
const MAX_DATASTREAM_CONTAINER_ENTRIES: usize = 1_000_000;
const MAX_DATASTREAM_JSON_DEPTH: usize = 128;

#[derive(Debug, Clone, Copy)]
enum JsonObjectOrdering {
    RustInsertion,
    NativeIteration,
}

fn ordered_object_entries<'a>(
    object: &'a Map<String, Value>,
    ordering: JsonObjectOrdering,
) -> Vec<(&'a String, &'a Value)> {
    let entries = object.iter().collect::<Vec<_>>();
    if matches!(ordering, JsonObjectOrdering::NativeIteration) {
        return entries;
    }
    vanilla_string_map_indices(entries.iter().map(|(key, _)| key.as_str()))
        .into_iter()
        .map(|index| entries[index])
        .collect()
}

fn vanilla_map_from_serialized_entries(
    entries: Vec<(String, Value)>,
) -> Map<String, Value> {
    let mut unique = Vec::<Option<(String, Value)>>::new();
    let mut seen = std::collections::BTreeSet::new();
    for (key, value) in entries {
        if seen.insert(key.clone()) {
            unique.push(Some((key, value)));
        }
    }
    let order = vanilla_string_map_indices(
        unique
            .iter()
            .filter_map(Option::as_ref)
            .map(|(key, _)| key.as_str()),
    );
    let mut object = Map::new();
    for index in order {
        let (key, value) = unique[index].take().expect("unique map entry");
        object.insert(key, value);
    }
    object
}

pub struct DataReader<R> {
    inner: R,
}

impl<R: Read + Seek> DataReader<R> {
    pub fn new(inner: R) -> Self { Self { inner } }
    pub fn position(&mut self) -> Result<u64> { self.inner.stream_position().context("read DataStream position") }
    pub fn seek(&mut self, position: u64) -> Result<()> {
        self.inner.seek(SeekFrom::Start(position)).context("seek DataStream")?;
        Ok(())
    }
    pub fn read_exact_bytes(&mut self, length: usize) -> Result<Vec<u8>> {
        self.read_exact_bytes_limited(length, usize::MAX)
    }
    pub fn read_exact_bytes_limited(&mut self, length: usize, maximum: usize) -> Result<Vec<u8>> {
        if length > maximum {
            bail!("DataStream byte sequence length {length} exceeds limit {maximum}");
        }
        let mut bytes = vec![0u8; length];
        self.inner.read_exact(&mut bytes).context("read DataStream bytes")?;
        Ok(bytes)
    }
    pub fn read_u8(&mut self) -> Result<u8> {
        let mut byte = [0u8; 1];
        self.inner.read_exact(&mut byte).context("read DataStream u8")?;
        Ok(byte[0])
    }
    pub fn read_bool(&mut self) -> Result<bool> { Ok(self.read_u8()? != 0) }
    pub fn read_u16(&mut self) -> Result<u16> {
        let mut bytes = [0u8; 2];
        self.inner.read_exact(&mut bytes).context("read DataStream u16")?;
        Ok(u16::from_be_bytes(bytes))
    }
    pub fn read_u32(&mut self) -> Result<u32> {
        let mut bytes = [0u8; 4];
        self.inner.read_exact(&mut bytes).context("read DataStream u32")?;
        Ok(u32::from_be_bytes(bytes))
    }
    pub fn read_i32(&mut self) -> Result<i32> {
        let mut bytes = [0u8; 4];
        self.inner.read_exact(&mut bytes).context("read DataStream i32")?;
        Ok(i32::from_be_bytes(bytes))
    }
    pub fn read_f32(&mut self) -> Result<f32> { Ok(f32::from_bits(self.read_u32()?)) }
    pub fn read_u64(&mut self) -> Result<u64> {
        let mut bytes = [0u8; 8];
        self.inner.read_exact(&mut bytes).context("read DataStream u64")?;
        Ok(u64::from_be_bytes(bytes))
    }
    pub fn read_i64(&mut self) -> Result<i64> {
        let mut bytes = [0u8; 8];
        self.inner.read_exact(&mut bytes).context("read DataStream i64")?;
        Ok(i64::from_be_bytes(bytes))
    }
    pub fn read_f64(&mut self) -> Result<f64> { Ok(f64::from_bits(self.read_u64()?)) }
    pub fn read_vlq_u64(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.read_u8()?;
            if value > (u64::MAX >> 7) {
                bail!("unsigned VLQ overflows u64 at byte {}", index + 1);
            }
            value = (value << 7) | u64::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("unsigned VLQ is too long")
    }
    pub fn read_vlq_i64(&mut self) -> Result<i64> {
        let encoded = self.read_vlq_u64()?;
        Ok(((encoded >> 1) as i64) ^ (-((encoded & 1) as i64)))
    }
    pub fn read_string(&mut self) -> Result<String> {
        self.read_string_limited(MAX_DATASTREAM_STRING_BYTES)
    }
    pub fn read_string_limited(&mut self, maximum: usize) -> Result<String> {
        let length = usize::try_from(self.read_vlq_u64()?).context("DataStream string length exceeds usize")?;
        String::from_utf8(self.read_exact_bytes_limited(length, maximum)?).context("DataStream string is not valid UTF-8")
    }
    pub fn read_json(&mut self) -> Result<Value> {
        self.read_json_at_depth(0)
    }

    /// Reads Starbound's `JsonObject` DataStream representation.
    ///
    /// This is deliberately different from `read_json`: native code serializes
    /// `JsonObject` as a map container (count + key + tagged Json value) without
    /// a leading Json type tag. Packed-asset metadata uses this representation.
    pub fn read_json_object(&mut self) -> Result<Map<String, Value>> {
        let count = usize::try_from(self.read_vlq_u64()?)
            .context("JSON object map length exceeds usize")?;
        if count > MAX_DATASTREAM_CONTAINER_ENTRIES {
            bail!("DataStream JSON object map length {count} exceeds limit {MAX_DATASTREAM_CONTAINER_ENTRIES}");
        }
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let key = self.read_string()?;
            let value = self.read_json_at_depth(1)?;
            entries.push((key, value));
        }
        // Native readMapContainer inserts in serialized order, keeps the first
        // duplicate, then exposes the resulting StringMap bucket order.
        Ok(vanilla_map_from_serialized_entries(entries))
    }
    fn read_json_at_depth(&mut self, depth: usize) -> Result<Value> {
        if depth > MAX_DATASTREAM_JSON_DEPTH {
            bail!("DataStream JSON nesting exceeds limit {MAX_DATASTREAM_JSON_DEPTH}");
        }
        let encoded_type = self.read_u8()?;
        let value_type = encoded_type.saturating_sub(1);
        match value_type {
            0 => Ok(Value::Null),
            1 => Number::from_f64(self.read_f64()?).map(Value::Number).ok_or_else(|| anyhow::anyhow!("DataStream JSON float is not finite")),
            2 => Ok(Value::Bool(self.read_bool()?)),
            3 => Ok(Value::Number(Number::from(self.read_vlq_i64()?))),
            4 => Ok(Value::String(self.read_string()?)),
            5 => {
                let count = usize::try_from(self.read_vlq_u64()?).context("JSON array length exceeds usize")?;
                if count > MAX_DATASTREAM_CONTAINER_ENTRIES {
                    bail!("DataStream JSON array length {count} exceeds limit {MAX_DATASTREAM_CONTAINER_ENTRIES}");
                }
                let mut array = Vec::with_capacity(count);
                for _ in 0..count {
                    array.push(self.read_json_at_depth(depth + 1)?);
                }
                Ok(Value::Array(array))
            }
            6 => {
                let count = usize::try_from(self.read_vlq_u64()?).context("JSON object length exceeds usize")?;
                if count > MAX_DATASTREAM_CONTAINER_ENTRIES {
                    bail!("DataStream JSON object length {count} exceeds limit {MAX_DATASTREAM_CONTAINER_ENTRIES}");
                }
                let mut entries = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = self.read_string()?;
                    let value = self.read_json_at_depth(depth + 1)?;
                    entries.push((key, value));
                }
                Ok(Value::Object(vanilla_map_from_serialized_entries(entries)))
            }
            other => bail!("unknown DataStream JSON type {other}"),
        }
    }
}

pub struct DataWriter<W> {
    inner: W,
}

impl<W: Write + Seek> DataWriter<W> {
    pub fn new(inner: W) -> Self { Self { inner } }
    pub fn position(&mut self) -> Result<u64> { self.inner.stream_position().context("read DataStream position") }
    pub fn seek(&mut self, position: u64) -> Result<()> {
        self.inner.seek(SeekFrom::Start(position)).context("seek DataStream")?;
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> { self.inner.flush().context("flush DataStream") }
    pub fn into_inner(self) -> W { self.inner }
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.inner.write_all(bytes).context("write DataStream bytes")
    }
    pub fn write_u8(&mut self, value: u8) -> Result<()> { self.write_bytes(&[value]) }
    pub fn write_bool(&mut self, value: bool) -> Result<()> { self.write_u8(u8::from(value)) }
    pub fn write_u16(&mut self, value: u16) -> Result<()> { self.write_bytes(&value.to_be_bytes()) }
    pub fn write_u32(&mut self, value: u32) -> Result<()> { self.write_bytes(&value.to_be_bytes()) }
    pub fn write_i32(&mut self, value: i32) -> Result<()> { self.write_bytes(&value.to_be_bytes()) }
    pub fn write_f32(&mut self, value: f32) -> Result<()> { self.write_u32(value.to_bits()) }
    pub fn write_u64(&mut self, value: u64) -> Result<()> { self.write_bytes(&value.to_be_bytes()) }
    pub fn write_i64(&mut self, value: i64) -> Result<()> { self.write_bytes(&value.to_be_bytes()) }
    pub fn write_f64(&mut self, value: f64) -> Result<()> { self.write_u64(value.to_bits()) }
    pub fn write_vlq_u64(&mut self, mut value: u64) -> Result<()> {
        let mut groups = [0u8; 10];
        let mut index = groups.len();
        loop {
            index -= 1;
            groups[index] = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                break;
            }
        }
        for position in index..groups.len() {
            let continuation = position + 1 != groups.len();
            self.write_u8(groups[position] | if continuation { 0x80 } else { 0 })?;
        }
        Ok(())
    }
    pub fn write_vlq_i64(&mut self, value: i64) -> Result<()> {
        let encoded = if value < 0 {
            ((-(value + 1)) as u64) << 1 | 1
        } else {
            (value as u64) << 1
        };
        self.write_vlq_u64(encoded)
    }
    pub fn write_string(&mut self, value: &str) -> Result<()> {
        self.write_vlq_u64(value.len() as u64)?;
        self.write_bytes(value.as_bytes())
    }
    /// Writes Starbound's `JsonObject` DataStream representation from map
    /// insertion order.
    ///
    /// Native `DataStream << JsonObject` writes a map container directly and
    /// does not emit the `Json::Type::Object + 1` tag used by `write_json`.
    pub fn write_json_object(&mut self, object: &Map<String, Value>) -> Result<()> {
        self.write_json_object_with_order(object, JsonObjectOrdering::RustInsertion)
    }

    /// Writes a JsonObject produced by `parse_starbound_json`.
    ///
    /// The parser has already reproduced JsonBuilderStream's reverse insertion
    /// and StringMap bucket order, so entries are serialized in their current
    /// native iteration order.
    pub fn write_parsed_json_object(&mut self, object: &Map<String, Value>) -> Result<()> {
        self.write_json_object_with_order(object, JsonObjectOrdering::NativeIteration)
    }

    fn write_json_object_with_order(
        &mut self,
        object: &Map<String, Value>,
        ordering: JsonObjectOrdering,
    ) -> Result<()> {
        self.write_vlq_u64(object.len() as u64)?;
        for (key, value) in ordered_object_entries(object, ordering) {
            self.write_string(key)?;
            self.write_json_with_order(value, ordering)?;
        }
        Ok(())
    }

    pub fn write_json(&mut self, value: &Value) -> Result<()> {
        self.write_json_with_order(value, JsonObjectOrdering::RustInsertion)
    }

    fn write_json_with_order(
        &mut self,
        value: &Value,
        ordering: JsonObjectOrdering,
    ) -> Result<()> {
        match value {
            Value::Null => self.write_u8(1),
            Value::Bool(value) => {
                self.write_u8(3)?;
                self.write_bool(*value)
            }
            Value::Number(number) => {
                if let Some(value) = starbound_wire_json_int(number) {
                    self.write_u8(4)?;
                    self.write_vlq_i64(value)
                } else {
                    let value = number
                        .as_f64()
                        .context("JSON number cannot be represented as f64")?;
                    self.write_u8(2)?;
                    self.write_f64(value)
                }
            }
            Value::String(value) => {
                self.write_u8(5)?;
                self.write_string(value)
            }
            Value::Array(array) => {
                self.write_u8(6)?;
                self.write_vlq_u64(array.len() as u64)?;
                for value in array {
                    self.write_json_with_order(value, ordering)?;
                }
                Ok(())
            }
            Value::Object(object) => {
                self.write_u8(7)?;
                self.write_vlq_u64(object.len() as u64)?;
                for (key, value) in ordered_object_entries(object, ordering) {
                    self.write_string(key)?;
                    self.write_json_with_order(value, ordering)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn parsed_json_object_preserves_native_iteration_order() {
        let parsed = crate::assets::json::parse_starbound_json(br#"{"a":1,"i":2}"#)
            .unwrap();
        let object = parsed.as_object().unwrap();
        let native = ordered_object_entries(object, JsonObjectOrdering::NativeIteration)
            .into_iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(native, vec!["i", "a"]);

        let generated = json!({"a": 1, "i": 2});
        let generated = ordered_object_entries(
            generated.as_object().unwrap(),
            JsonObjectOrdering::RustInsertion,
        )
        .into_iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
        assert_eq!(generated, vec!["a", "i"]);
    }

    #[test]
    fn writes_starbound_msb_first_vlq() {
        let mut cursor = Cursor::new(Vec::new());
        DataWriter::new(&mut cursor).write_vlq_u64(128).unwrap();
        assert_eq!(cursor.into_inner(), vec![0x81, 0x00]);
    }

    #[test]
    fn round_trips_json() {
        let value = json!({"null": null, "bool": true, "int": -65, "float": 1.25, "array": [1, "two"]});
        let mut cursor = Cursor::new(Vec::new());
        DataWriter::new(&mut cursor).write_json(&value).unwrap();
        cursor.set_position(0);
        let decoded = DataReader::new(&mut cursor).read_json().unwrap();
        assert!(crate::assets::star_json::star_json_eq(&decoded, &value));
    }

    #[test]
    fn writes_unsigned_json_integer_with_native_int64_bits() {
        let original = u64::MAX;
        let value = Value::Number(original.into());
        let mut cursor = Cursor::new(Vec::new());
        DataWriter::new(&mut cursor).write_json(&value).unwrap();
        cursor.set_position(0);
        let decoded = DataReader::new(&mut cursor).read_json().unwrap();
        let signed = decoded.as_i64().expect("wire Json integer is signed");
        assert_eq!(signed, -1);
        assert_eq!(signed as u64, original);
    }

    #[test]
    fn reads_native_json_object_map_without_a_type_tag() {
        // Native `JsonObject{{"name", "base"}}` is serialized as:
        // map-count, key string, then a tagged Json string value.
        let bytes = vec![0x01, 0x04, b'n', b'a', b'm', b'e', 0x05, 0x04, b'b', b'a', b's', b'e'];
        let mut cursor = Cursor::new(bytes);
        let decoded = DataReader::new(&mut cursor).read_json_object().unwrap();
        assert_eq!(decoded.get("name"), Some(&json!("base")));
    }

    #[test]
    fn duplicate_native_json_object_keys_keep_first_value() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = DataWriter::new(&mut cursor);
            writer.write_vlq_u64(2).unwrap();
            writer.write_string("name").unwrap();
            writer.write_json(&json!("first")).unwrap();
            writer.write_string("name").unwrap();
            writer.write_json(&json!("second")).unwrap();
        }
        cursor.set_position(0);
        let decoded = DataReader::new(&mut cursor).read_json_object().unwrap();
        assert_eq!(decoded.get("name"), Some(&json!("first")));
    }

    #[test]
    fn round_trips_native_json_object_map() {
        let object = json!({"name":"base","priority":7,"requires":[]})
            .as_object()
            .unwrap()
            .clone();
        let mut cursor = Cursor::new(Vec::new());
        DataWriter::new(&mut cursor).write_json_object(&object).unwrap();
        cursor.set_position(0);
        let decoded = DataReader::new(&mut cursor).read_json_object().unwrap();
        assert_eq!(decoded.len(), object.len());
        for (key, expected) in &object {
            let actual = decoded.get(key).expect("round-tripped key");
            assert!(crate::assets::star_json::star_json_eq(actual, expected));
        }
    }
}
