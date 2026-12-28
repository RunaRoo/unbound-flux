use super::{packet_type::PacketType, vlq};
use anyhow::{bail, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use std::io::{Read, Write};

const COMPRESSION_THRESHOLD: usize = 64;
const VANILLA_COMPRESSION_LEVEL: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketGroup {
    pub packet_type: PacketType,
    /// Concatenated bodies of one or more packets sharing `packet_type`, in
    /// Vanilla DataStream form. Framing and compression have already been removed.
    pub payload: Vec<u8>,
}

pub struct FrameDecoder {
    buffer: Vec<u8>,
    consumed: usize,
    max_wire_bytes: usize,
    max_payload_bytes: usize,
}

impl FrameDecoder {
    pub fn new(max_wire_bytes: usize, max_payload_bytes: usize) -> Self {
        Self {
            buffer: Vec::with_capacity(64 * 1024),
            consumed: 0,
            max_wire_bytes,
            max_payload_bytes,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        // `push` happens before `next_group`, so one socket read may contain
        // the tail of the current maximum-sized frame plus the beginning of
        // the next frame. Keep the aggregate bounded without rejecting that
        // valid TCP coalescing case.
        let aggregate_limit = self.max_wire_bytes.saturating_mul(2).saturating_add(32);
        if self.pending_bytes().saturating_add(bytes.len()) > aggregate_limit {
            bail!("network frame buffer exceeds configured aggregate limit");
        }
        if self.consumed > 0 {
            self.compact();
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    pub fn pending_bytes(&self) -> usize {
        self.buffer.len().saturating_sub(self.consumed)
    }

    pub fn next_group(&mut self) -> Result<Option<PacketGroup>> {
        let input = &self.buffer[self.consumed..];
        if input.len() < 2 {
            return Ok(None);
        }
        let packet_type = PacketType::from_u8(input[0])?;
        let Some((signed_length, length_bytes)) = vlq::decode_i64_prefix(&input[1..])? else {
            return Ok(None);
        };
        let compressed = signed_length < 0;
        let wire_length_u64 = if compressed {
            signed_length
                .checked_neg()
                .ok_or_else(|| anyhow::anyhow!("invalid signed frame length"))? as u64
        } else {
            signed_length as u64
        };
        let wire_length = usize::try_from(wire_length_u64).context("frame length does not fit usize")?;
        if wire_length == 0 {
            bail!("empty Starbound packet group for {}", packet_type.name());
        }
        if wire_length > self.max_wire_bytes {
            bail!("wire packet group {} exceeds {} bytes", wire_length, self.max_wire_bytes);
        }
        let header = 1 + length_bytes;
        if input.len() < header + wire_length {
            return Ok(None);
        }
        let wire_payload = &input[header..header + wire_length];
        let payload = if compressed {
            decompress_limited(wire_payload, self.max_payload_bytes)
                .with_context(|| format!("decompress {} packet group", packet_type.name()))?
        } else {
            if wire_length > self.max_payload_bytes {
                bail!("packet payload {} exceeds {} bytes", wire_length, self.max_payload_bytes);
            }
            wire_payload.to_vec()
        };
        if payload.is_empty() {
            bail!("decoded empty Starbound packet group for {}", packet_type.name());
        }
        self.consumed += header + wire_length;
        if self.consumed == self.buffer.len() || self.consumed > 256 * 1024 {
            self.compact();
        }
        Ok(Some(PacketGroup { packet_type, payload }))
    }

    fn compact(&mut self) {
        if self.consumed == 0 {
            return;
        }
        self.buffer.drain(..self.consumed);
        self.consumed = 0;
    }
}

pub fn encode_group(
    group: &PacketGroup,
    max_wire_bytes: usize,
    max_payload_bytes: usize,
) -> Result<Vec<u8>> {
    if group.payload.is_empty() {
        bail!("cannot encode an empty {} packet group", group.packet_type.name());
    }
    if group.payload.len() > max_payload_bytes {
        bail!(
            "{} packet payload {} exceeds {} bytes",
            group.packet_type.name(),
            group.payload.len(),
            max_payload_bytes
        );
    }
    let compressed = if group.payload.len() > COMPRESSION_THRESHOLD {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(VANILLA_COMPRESSION_LEVEL));
        encoder.write_all(&group.payload)?;
        Some(encoder.finish()?)
    } else {
        None
    };
    let (wire_payload, signed_length) = match compressed.as_ref() {
        Some(bytes) if bytes.len() < group.payload.len() => {
            let len = i64::try_from(bytes.len()).context("compressed packet group too large")?;
            (bytes.as_slice(), -len)
        }
        _ => {
            let len = i64::try_from(group.payload.len()).context("packet group too large")?;
            (group.payload.as_slice(), len)
        }
    };
    if wire_payload.len() > max_wire_bytes {
        bail!("encoded packet group exceeds wire limit");
    }
    let mut output = Vec::with_capacity(1 + 10 + wire_payload.len());
    output.push(group.packet_type.as_u8());
    vlq::encode_i64(signed_length, &mut output);
    output.extend_from_slice(wire_payload);
    Ok(output)
}

fn decompress_limited(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let decoder = ZlibDecoder::new(input);
    let mut limited = decoder.take((limit as u64).saturating_add(1));
    let mut output = Vec::with_capacity(input.len().saturating_mul(2).min(limit));
    limited.read_to_end(&mut output)?;
    if output.len() > limit {
        bail!("decompressed packet group exceeds {} bytes", limit);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_frame_round_trip() {
        let group = PacketGroup {
            packet_type: PacketType::ClientContextUpdate,
            payload: vec![7; 2048],
        };
        let encoded = encode_group(&group, 64 << 20, 64 << 20).unwrap();
        let mut decoder = FrameDecoder::new(64 << 20, 64 << 20);
        for byte in encoded {
            decoder.push(&[byte]).unwrap();
        }
        assert_eq!(decoder.next_group().unwrap(), Some(group));
        assert_eq!(decoder.next_group().unwrap(), None);
    }

    #[test]
    fn exact_vanilla_ping_frame() {
        let group = PacketGroup {
            packet_type: PacketType::Ping,
            payload: vec![0],
        };
        // PacketType 49, signed VLQ(+1) = zigzag 2, then the one-byte body.
        assert_eq!(encode_group(&group, 1024, 1024).unwrap(), [49, 2, 0]);
    }

    #[test]
    fn multiple_frames_are_preserved() {
        let groups = [
            PacketGroup { packet_type: PacketType::Ping, payload: vec![0] },
            PacketGroup { packet_type: PacketType::ChatSend, payload: b"payload".to_vec() },
        ];
        let mut all = Vec::new();
        for group in &groups {
            all.extend(encode_group(group, 1024, 1024).unwrap());
        }
        let mut decoder = FrameDecoder::new(1024, 1024);
        decoder.push(&all).unwrap();
        assert_eq!(decoder.next_group().unwrap(), Some(groups[0].clone()));
        assert_eq!(decoder.next_group().unwrap(), Some(groups[1].clone()));
    }
}
