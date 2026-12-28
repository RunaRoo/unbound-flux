use super::vlq;
use crate::assets::star_json::starbound_wire_json_int;
use anyhow::{bail, Context, Result};
use serde_json::Value;

/// Reader for Vanilla Starbound `DataStream` encoding (big-endian primitives,
/// MSB-first VLQ lengths, UTF-8 strings).
pub struct DataReader<'a> {
    input: &'a [u8],
    position: usize,
    stored: bool,
}

impl<'a> DataReader<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self { input, position: 0, stored: false }
    }

    /// A reader for save files: a NaN or infinity that a script once stored
    /// reads as null instead of making the whole file unreadable.
    pub fn stored(input: &'a [u8]) -> Self {
        Self { stored: true, ..Self::new(input) }
    }

    pub fn position(&self) -> usize { self.position }
    /// Bytes already read: `[start, start + length)` of the input.
    pub fn slice(&self, start: usize, length: usize) -> &'a [u8] { &self.input[start..start + length] }
    pub fn remaining(&self) -> usize { self.input.len().saturating_sub(self.position) }
    pub fn is_empty(&self) -> bool { self.remaining() == 0 }

    pub fn finish(self) -> Result<()> {
        if self.is_empty() {
            Ok(())
        } else {
            bail!("{} trailing DataStream bytes", self.remaining())
        }
    }

    pub fn read_exact(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self.position.checked_add(length).context("DataStream position overflow")?;
        if end > self.input.len() {
            bail!("unexpected end of DataStream: need {length}, have {}", self.remaining());
        }
        let bytes = &self.input[self.position..end];
        self.position = end;
        Ok(bytes)
    }

    pub fn skip(&mut self, length: usize) -> Result<()> {
        self.read_exact(length).map(|_| ())
    }

    pub fn read_u8(&mut self) -> Result<u8> { Ok(self.read_exact(1)?[0]) }
    pub fn read_bool(&mut self) -> Result<bool> { Ok(self.read_u8()? != 0) }

    pub fn read_i16(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.read_exact(2)?.try_into().unwrap()))
    }

    pub fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.read_exact(2)?.try_into().unwrap()))
    }

    pub fn read_i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.read_exact(4)?.try_into().unwrap()))
    }

    pub fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.read_exact(4)?.try_into().unwrap()))
    }

    pub fn read_i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.read_exact(8)?.try_into().unwrap()))
    }

    pub fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.read_exact(8)?.try_into().unwrap()))
    }

    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub fn read_vlq_u64(&mut self) -> Result<u64> {
        let Some((value, used)) = vlq::decode_u64_prefix(&self.input[self.position..])? else {
            bail!("unexpected end of VLQ value");
        };
        self.position += used;
        Ok(value)
    }

    pub fn read_vlq_i64(&mut self) -> Result<i64> {
        let Some((value, used)) = vlq::decode_i64_prefix(&self.input[self.position..])? else {
            bail!("unexpected end of signed VLQ value");
        };
        self.position += used;
        Ok(value)
    }

    /// `DataStream::readVlqS`: a size_t as VlqU(i + 1), 0 meaning NPos (None).
    pub fn read_vlq_size(&mut self) -> Result<Option<usize>> {
        Ok(match self.read_vlq_u64()? {
            0 => None,
            n => Some(usize::try_from(n - 1).context("VlqS size does not fit usize")?),
        })
    }

    pub fn read_length(&mut self) -> Result<usize> {
        usize::try_from(self.read_vlq_u64()?).context("DataStream length does not fit usize")
    }

    pub fn read_bytes(&mut self) -> Result<Vec<u8>> {
        let length = self.read_length()?;
        Ok(self.read_exact(length)?.to_vec())
    }

    pub fn read_bytes_limited(&mut self, maximum: usize) -> Result<Vec<u8>> {
        let length = self.read_length()?;
        if length > maximum {
            bail!("DataStream byte array exceeds safety limit: {length} > {maximum}");
        }
        Ok(self.read_exact(length)?.to_vec())
    }

    pub fn skip_bytes(&mut self) -> Result<usize> {
        let length = self.read_length()?;
        self.skip(length)?;
        Ok(length)
    }

    pub fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes()?;
        String::from_utf8(bytes).context("invalid UTF-8 in Starbound String")
    }

    pub fn read_uuid(&mut self) -> Result<[u8; 16]> {
        Ok(self.read_exact(16)?.try_into().unwrap())
    }

    /// Read Starbound's binary `Json` representation.
    ///
    /// The decoder is intentionally bounded because packet JSON is supplied by
    /// an untrusted client. Vanilla uses type tags 1..=7 for null, float, bool,
    /// integer, string, array and object respectively.
    pub fn read_json(&mut self) -> Result<Value> {
        self.read_json_inner(0)
    }

    /// Read a `JsonArray` written directly as a DataStream container.
    ///
    /// Vanilla packet fields typed as `JsonArray` do not include the generic
    /// Json array tag (`6`); they begin with the container length and then
    /// contain individually tagged Json values.
    pub fn read_json_array(&mut self) -> Result<Value> {
        const MAX_JSON_CONTAINER_ITEMS: usize = 1_000_000;
        let length = self.read_length()?;
        if length > MAX_JSON_CONTAINER_ITEMS {
            bail!("Starbound JsonArray exceeds safety limit: {length}");
        }
        let mut values = Vec::with_capacity(length);
        for _ in 0..length {
            values.push(self.read_json_inner(1)?);
        }
        Ok(Value::Array(values))
    }

    fn read_json_inner(&mut self, depth: usize) -> Result<Value> {
        const MAX_JSON_DEPTH: usize = 128;
        const MAX_JSON_CONTAINER_ITEMS: usize = 1_000_000;
        if depth > MAX_JSON_DEPTH {
            bail!("Starbound JSON nesting exceeds {MAX_JSON_DEPTH}");
        }
        match self.read_u8()? {
            1 => Ok(Value::Null),
            2 => {
                let value = self.read_f64()?;
                if self.stored && !value.is_finite() { return Ok(Value::Null); }
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .context("non-finite Starbound JSON floating-point value")
            }
            3 => Ok(Value::Bool(self.read_bool()?)),
            4 => Ok(Value::Number(self.read_vlq_i64()?.into())),
            5 => Ok(Value::String(self.read_string()?)),
            6 => {
                let length = self.read_length()?;
                if length > MAX_JSON_CONTAINER_ITEMS {
                    bail!("Starbound JSON array exceeds safety limit: {length}");
                }
                let mut values = Vec::with_capacity(length);
                for _ in 0..length {
                    values.push(self.read_json_inner(depth + 1)?);
                }
                Ok(Value::Array(values))
            }
            7 => {
                let length = self.read_length()?;
                if length > MAX_JSON_CONTAINER_ITEMS {
                    bail!("Starbound JSON object exceeds safety limit: {length}");
                }
                let mut values = serde_json::Map::new();
                for _ in 0..length {
                    let key = self.read_string()?;
                    let value = self.read_json_inner(depth + 1)?;
                    if values.insert(key.clone(), value).is_some() {
                        bail!("duplicate Starbound JSON object key '{key}'");
                    }
                }
                Ok(Value::Object(values))
            }
            tag => bail!("unknown Starbound JSON type tag {tag}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `writeVlqS` / `readVlqS`: index + 1 as an unsigned VLQ, 0 for NPos.
    #[test]
    fn vlq_size_matches_vanilla() {
        let mut w = DataWriter::new();
        w.write_vlq_size(Some(0));
        w.write_vlq_size(None);
        w.write_vlq_size(Some(200));
        let bytes = w.into_inner();
        assert_eq!(&bytes[..2], &[1, 0]);
        let mut r = DataReader::new(&bytes);
        assert_eq!(r.read_vlq_size().unwrap(), Some(0));
        assert_eq!(r.read_vlq_size().unwrap(), None);
        assert_eq!(r.read_vlq_size().unwrap(), Some(200));
    }

    #[test]
    fn reads_big_endian_and_starbound_lengths() {
        let bytes = [0x12, 0x34, 0x81, 0x00];
        let mut reader = DataReader::new(&bytes);
        assert_eq!(reader.read_u16().unwrap(), 0x1234);
        assert_eq!(reader.read_length().unwrap(), 128);
        reader.finish().unwrap();
    }

    #[test]
    fn starbound_json_round_trips_nested_values() {
        let value = serde_json::json!({
            "array": [null, true, -7, 1.25, "Flux"],
            "object": {"key": "value"}
        });
        let mut writer = DataWriter::new();
        writer.write_json(&value).unwrap();
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        assert_eq!(reader.read_json().unwrap(), value);
        reader.finish().unwrap();
    }

    #[test]
    fn starbound_json_unsigned_integer_preserves_native_bits() {
        let original = 16_434_715_966_272_785_485u64;
        let value = Value::Number(original.into());
        let mut writer = DataWriter::new();
        writer.write_json(&value).unwrap();
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        let decoded = reader.read_json().unwrap();
        let signed = decoded.as_i64().expect("wire Json integer is signed");
        assert_eq!(signed, original as i64);
        assert_eq!(signed as u64, original);
        reader.finish().unwrap();
    }


    #[test]
    fn direct_json_array_has_no_generic_array_tag() {
        let values = vec![Value::String("hello".into()), Value::Bool(true)];
        let mut writer = DataWriter::new();
        writer.write_json_array(&values).unwrap();
        let bytes = writer.into_inner();
        assert_eq!(bytes[0], 2); // container length, not generic Json tag 6
        let mut reader = DataReader::new(&bytes);
        assert_eq!(reader.read_json_array().unwrap(), Value::Array(values));
        reader.finish().unwrap();
    }

    #[test]
    fn w0_datastream_golden_fixture() {
        let mut writer = DataWriter::new();
        writer.write_bool(true);
        writer.write_u16(0x1234);
        writer.write_i32(-1_234_567);
        writer.write_u32(0x89ab_cdef);
        writer.write_i64(-123_456_789_012_345);
        writer.write_u64(0x0123_4567_89ab_cdef);
        writer.write_f32(1.5);
        writer.write_f64(-42.25);
        writer.write_vlq_u64(128);
        writer.write_vlq_i64(-65);
        writer.write_string("Flux W0");
        let actual = writer.into_inner().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let expected = include_str!("../../../tests/fixtures/w0/datastream.hex").trim();
        assert_eq!(actual, expected);
    }
}

/// Writer for Vanilla Starbound `DataStream` encoding.
#[derive(Debug, Clone, Default)]
pub struct DataWriter {
    output: Vec<u8>,
}

impl DataWriter {
    pub fn new() -> Self { Self::default() }
    pub fn into_inner(self) -> Vec<u8> { self.output }
    pub fn write_u8(&mut self, value: u8) { self.output.push(value); }
    pub fn write_i8(&mut self, value: i8) { self.output.push(value as u8); }
    pub fn write_bool(&mut self, value: bool) { self.write_u8(u8::from(value)); }
    pub fn write_i16(&mut self, value: i16) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_u16(&mut self, value: u16) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_i32(&mut self, value: i32) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_u32(&mut self, value: u32) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_i64(&mut self, value: i64) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_u64(&mut self, value: u64) { self.output.extend_from_slice(&value.to_be_bytes()); }
    pub fn write_f32(&mut self, value: f32) { self.write_u32(value.to_bits()); }
    pub fn write_f64(&mut self, value: f64) { self.write_u64(value.to_bits()); }
    pub fn write_vlq_u64(&mut self, value: u64) { vlq::encode_u64(value, &mut self.output); }
    pub fn write_vlq_i64(&mut self, value: i64) { vlq::encode_i64(value, &mut self.output); }
    /// `DataStream::writeVlqS`: VlqU(i + 1), 0 for NPos (None).
    pub fn write_vlq_size(&mut self, value: Option<usize>) { self.write_vlq_u64(value.map_or(0, |i| i as u64 + 1)); }
    pub fn write_bytes(&mut self, value: &[u8]) {
        self.write_vlq_u64(value.len() as u64);
        self.output.extend_from_slice(value);
    }
    pub fn write_string(&mut self, value: &str) { self.write_bytes(value.as_bytes()); }
    /// Append already-encoded DataStream bytes (no length prefix).
    pub fn write_raw(&mut self, value: &[u8]) { self.output.extend_from_slice(value); }
    pub fn write_uuid(&mut self, value: &[u8; 16]) { self.output.extend_from_slice(value); }

    /// Write a directly-serialized `JsonArray` container without the generic
    /// Json type tag. This matches fields declared as `JsonArray` in Vanilla.
    pub fn write_json_array(&mut self, values: &[Value]) -> Result<()> {
        self.write_vlq_u64(values.len() as u64);
        for value in values {
            self.write_json(value)?;
        }
        Ok(())
    }

    pub fn write_json(&mut self, value: &Value) -> Result<()> {
        match value {
            Value::Null => self.write_u8(1),
            Value::Bool(value) => {
                self.write_u8(3);
                self.write_bool(*value);
            }
            Value::Number(number) => {
                if let Some(value) = starbound_wire_json_int(number) {
                    self.write_u8(4);
                    self.write_vlq_i64(value);
                } else {
                    self.write_u8(2);
                    self.write_f64(number.as_f64().context("JSON number cannot be represented as f64")?);
                }
            }
            Value::String(value) => {
                self.write_u8(5);
                self.write_string(value);
            }
            Value::Array(array) => {
                self.write_u8(6);
                self.write_vlq_u64(array.len() as u64);
                for value in array {
                    self.write_json(value)?;
                }
            }
            Value::Object(object) => {
                self.write_u8(7);
                self.write_vlq_u64(object.len() as u64);
                for (key, value) in object {
                    self.write_string(key);
                    self.write_json(value)?;
                }
            }
        }
        Ok(())
    }
}
