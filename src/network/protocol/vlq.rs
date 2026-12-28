use anyhow::{bail, Result};

/// Decodes Starbound's most-significant-group-first unsigned VLQ.
pub fn decode_u64_prefix(input: &[u8]) -> Result<Option<(u64, usize)>> {
    let mut value = 0u64;
    for (index, &octet) in input.iter().take(10).enumerate() {
        if value > (u64::MAX >> 7) {
            bail!("VLQ value exceeds 64 bits at byte {}", index + 1);
        }
        value = (value << 7) | u64::from(octet & 0x7f);
        if octet & 0x80 == 0 {
            return Ok(Some((value, index + 1)));
        }
    }
    if input.len() < 10 {
        Ok(None)
    } else {
        bail!("unterminated VLQ value")
    }
}

pub fn decode_i64_prefix(input: &[u8]) -> Result<Option<(i64, usize)>> {
    let Some((source, used)) = decode_u64_prefix(input)? else {
        return Ok(None);
    };
    let value = if source & 1 != 0 {
        -((source >> 1) as i64) - 1
    } else {
        (source >> 1) as i64
    };
    Ok(Some((value, used)))
}

pub fn encode_u64(mut value: u64, output: &mut Vec<u8>) {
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
        output.push(groups[position] | if continuation { 0x80 } else { 0 });
    }
}

pub fn encode_i64(value: i64, output: &mut Vec<u8>) {
    let encoded = if value < 0 {
        ((-(value + 1)) as u64) << 1 | 1
    } else {
        (value as u64) << 1
    };
    encode_u64(encoded, output);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_round_trip() {
        for value in [i64::MIN, -1_000_000, -65, -64, -1, 0, 1, 63, 64, 127, 128, i64::MAX] {
            let mut bytes = Vec::new();
            encode_i64(value, &mut bytes);
            let decoded = decode_i64_prefix(&bytes).unwrap().unwrap();
            assert_eq!(decoded, (value, bytes.len()));
        }
    }

    #[test]
    fn unsigned_matches_starbound_examples() {
        let mut bytes = Vec::new();
        encode_u64(0, &mut bytes);
        assert_eq!(bytes, [0]);
        bytes.clear();
        encode_u64(128, &mut bytes);
        assert_eq!(bytes, [0x81, 0x00]);
    }
}
