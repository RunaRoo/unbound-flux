use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::{Path, PathBuf}};

const ENGINE_STATE_MAGIC: &str = "UNBOUND-ENGINE-NB";
const ENGINE_STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineState {
    pub magic: String,
    pub format_version: u32,
    pub phase: EngineStatePhase,
    pub overhauled: bool,
    pub profile_digest: String,
    #[serde(alias = "distributionDigest")]
    pub tuning_digest: String,
    #[serde(default)]
    pub compiled_manifest_digest: String,
    pub compiled_at_utc: String,
    pub profile_count: usize,
    pub cache_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EngineStatePhase {
    Bootstrapped,
    Active,
}

impl EngineState {
    pub fn bootstrapped(tuning_digest: String) -> Self {
        Self {
            magic: ENGINE_STATE_MAGIC.into(),
            format_version: ENGINE_STATE_VERSION,
            phase: EngineStatePhase::Bootstrapped,
            overhauled: false,
            profile_digest: String::new(),
            tuning_digest,
            compiled_manifest_digest: String::new(),
            compiled_at_utc: crate::runtime::utc_now_rfc3339(),
            profile_count: 0,
            cache_generation: 0,
        }
    }

    pub fn activate(
        &mut self,
        profile_digest: String,
        profile_count: usize,
        tuning_digest: String,
        compiled_manifest_digest: String,
    ) {
        self.phase = EngineStatePhase::Active;
        self.overhauled = true;
        self.profile_digest = profile_digest;
        self.profile_count = profile_count;
        self.tuning_digest = tuning_digest;
        self.compiled_manifest_digest = compiled_manifest_digest;
        self.compiled_at_utc = crate::runtime::utc_now_rfc3339();
        self.cache_generation = self.cache_generation.saturating_add(1);
    }

    pub fn validate(&self) -> Result<()> {
        if self.magic != ENGINE_STATE_MAGIC {
            bail!("engine.nb magic mismatch");
        }
        if self.format_version != ENGINE_STATE_VERSION {
            bail!("engine.nb version {} is unsupported", self.format_version);
        }
        Ok(())
    }
}

pub fn write_engine_state(path: &Path, state: &EngineState) -> Result<()> {
    let bytes = serde_json::to_vec(state).context("serialize engine.nb state")?;
    let encoded = base64_encode(&bytes);
    let temporary = path.with_extension("nb.tmp");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create engine-state directory {}", parent.display()))?;
    }
    fs::write(&temporary, format!("{encoded}\n"))
        .with_context(|| format!("write temporary engine state {}", temporary.display()))?;
    replace_file(&temporary, path)
        .with_context(|| format!("publish engine state {}", path.display()))?;
    Ok(())
}

pub fn read_engine_state(path: &Path) -> Result<EngineState> {
    let encoded = fs::read_to_string(path)
        .with_context(|| format!("read engine state {}", path.display()))?;
    let bytes = base64_decode(encoded.trim()).context("decode Base64 engine.nb")?;
    let state: EngineState = serde_json::from_slice(&bytes).context("parse engine.nb payload")?;
    state.validate()?;
    Ok(state)
}

/// Hashes only administrator-editable WorldGen sources. Generated caches,
/// reports, archived contracts and `engine.nb` never affect the source digest.
pub fn digest_tuning_sources(root: &Path) -> Result<String> {
    let mut files = Vec::new();
    let universe = root.join("Universe.json");
    if universe.is_file() {
        files.push(("Universe.json".to_owned(), universe));
    }
    collect_json_files(root, &root.join("worlds"), &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    for (relative, path) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(fs::read(&path).with_context(|| format!("read {} for digest", path.display()))?);
        hasher.update([0xff]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn digest_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {} for digest", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_json_files(root: &Path, current: &Path, output: &mut Vec<(String, PathBuf)>) -> Result<()> {
    if !current.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(current).with_context(|| format!("read directory {}", current.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_json_files(root, &path, output)?;
        } else if path.extension().and_then(|value| value.to_str()) == Some("json") {
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            output.push((relative, path));
        }
    }
    Ok(())
}

fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(windows)]
    if destination.exists() {
        fs::remove_file(destination)
            .with_context(|| format!("remove {}", destination.display()))?;
    }
    fs::rename(source, destination).with_context(|| {
        format!("replace {} with {}", destination.display(), source.display())
    })
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut index = 0;
    while index < bytes.len() {
        let a = bytes[index];
        let b = bytes.get(index + 1).copied().unwrap_or(0);
        let c = bytes.get(index + 2).copied().unwrap_or(0);
        output.push(TABLE[(a >> 2) as usize] as char);
        output.push(TABLE[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        output.push(if index + 1 < bytes.len() { TABLE[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char } else { '=' });
        output.push(if index + 2 < bytes.len() { TABLE[(c & 0x3f) as usize] as char } else { '=' });
        index += 3;
    }
    output
}

fn base64_decode(source: &str) -> Result<Vec<u8>> {
    if source.len() % 4 != 0 {
        bail!("Base64 length is not divisible by four");
    }
    let mut output = Vec::with_capacity(source.len() / 4 * 3);
    for chunk in source.as_bytes().chunks_exact(4) {
        let a = decode_char(chunk[0])?;
        let b = decode_char(chunk[1])?;
        let c = if chunk[2] == b'=' { 0 } else { decode_char(chunk[2])? };
        let d = if chunk[3] == b'=' { 0 } else { decode_char(chunk[3])? };
        output.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            output.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            output.push((c << 6) | d);
        }
    }
    Ok(output)
}

fn decode_char(value: u8) -> Result<u8> {
    match value {
        b'A'..=b'Z' => Ok(value - b'A'),
        b'a'..=b'z' => Ok(value - b'a' + 26),
        b'0'..=b'9' => Ok(value - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => bail!("invalid Base64 character"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        let bytes = b"transparent engine hood";
        assert_eq!(base64_decode(&base64_encode(bytes)).unwrap(), bytes);
    }
}
