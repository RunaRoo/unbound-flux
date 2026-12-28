//! The file format of stored World data, and the only place that compresses it.
//!
//! A *record* is a 48-byte header (kind, form, unpacked size, SHA-256 of the
//! unpacked data) and the data, stored plain or compressed (zlib). The header
//! is never compressed: it tells what a file is without unpacking it. Tile
//! sectors and World metadata are always records.
//!
//! World JSON is a plain `.json` file while it is small or compression is off,
//! else a compressed record in `<name>.json.z`. The rest of Flux only knows the
//! `.json` path; the functions here find the form that is on disk.
use super::writeback::{publish, Durability};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, ffi::OsString, fs, io::{Read, Write}, path::{Path, PathBuf},
    sync::{atomic::{AtomicU32, AtomicUsize, Ordering}, Mutex}, time::SystemTime};

pub const HEADER_BYTES: usize = 8 + 8 + 32;
const JSON_MAGIC: &[u8; 8] = b"FLXW2J\0\x01";
/// The letter that names the kind; lowercase when the data is compressed.
const KIND_BYTE: usize = 5;
/// Smaller JSON stays a readable file: it takes one disk block either way.
const PLAIN_JSON_BELOW: usize = 4096;
/// A guard against corrupt files, not a content limit.
pub const MAX_UNPACKED: usize = 1024 * 1024 * 1024;

/// `storage.world_compress`: zlib level + 1, 0 = off.
static LEVEL: AtomicU32 = AtomicU32::new(0);
pub fn set_level(level: Option<u32>) { LEVEL.store(level.map_or(0, |l| l.min(9) + 1), Ordering::Relaxed); }
pub fn level() -> Option<u32> { LEVEL.load(Ordering::Relaxed).checked_sub(1) }

/// A plain record of `data`.
pub fn seal(magic: &[u8; 8], data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + data.len());
    bytes.extend_from_slice(magic);
    bytes.extend_from_slice(&(data.len() as u64).to_be_bytes());
    bytes.extend_from_slice(&Sha256::digest(data));
    bytes.extend_from_slice(data);
    bytes
}

fn is_packed(record: &[u8]) -> bool {
    record.len() >= HEADER_BYTES && record.starts_with(b"FLXW2") && record[KIND_BYTE].is_ascii_lowercase()
}

/// Compress a plain record. `None`: it already is, or `level` is off.
pub fn pack(record: &[u8], level: Option<u32>) -> Option<Vec<u8>> {
    let level = level?;
    if record.len() < HEADER_BYTES || is_packed(record) { return None; }
    let mut bytes = Vec::with_capacity(HEADER_BYTES + record.len() / 8);
    bytes.extend_from_slice(&record[..HEADER_BYTES]);
    bytes[KIND_BYTE] = bytes[KIND_BYTE].to_ascii_lowercase();
    let mut encoder = flate2::write::ZlibEncoder::new(bytes, flate2::Compression::new(level));
    // Writing to memory cannot fail.
    encoder.write_all(&record[HEADER_BYTES..]).ok()?;
    encoder.finish().ok()
}

/// The plain record; its checksum is checked by `open`.
pub fn unpack(record: &[u8], maximum: usize) -> Result<Cow<'_, [u8]>> {
    if !is_packed(record) { return Ok(Cow::Borrowed(record)); }
    let size = data_size(record, maximum)?;
    let mut bytes = Vec::with_capacity(HEADER_BYTES + size.min(1 << 22));
    bytes.extend_from_slice(&record[..HEADER_BYTES]);
    bytes[KIND_BYTE] = bytes[KIND_BYTE].to_ascii_uppercase();
    flate2::read::ZlibDecoder::new(&record[HEADER_BYTES..]).take(size as u64 + 1).read_to_end(&mut bytes)
        .context("inflate stored record")?;
    Ok(Cow::Owned(bytes))
}

fn data_size(record: &[u8], maximum: usize) -> Result<usize> {
    let size = usize::try_from(u64::from_be_bytes(record[8..16].try_into()?)).context("stored record size does not fit usize")?;
    if size > maximum { bail!("stored record declares excessive data: {size}"); }
    Ok(size)
}

/// The checked data of a record in either form.
pub fn open<'a>(record: &'a [u8], magic: &[u8; 8], maximum: usize) -> Result<Cow<'a, [u8]>> {
    if record.len() < HEADER_BYTES || !record[..8].eq_ignore_ascii_case(magic) { bail!("invalid stored record header"); }
    let size = data_size(record, maximum)?;
    let digest: [u8; 32] = record[16..48].try_into()?;
    let data = match unpack(record, maximum)? {
        Cow::Borrowed(bytes) => Cow::Borrowed(&bytes[HEADER_BYTES..]),
        Cow::Owned(mut bytes) => { bytes.drain(..HEADER_BYTES); Cow::Owned(bytes) }
    };
    if data.len() != size { bail!("stored record length mismatch: header={size}, actual={}", data.len()); }
    if <[u8; 32]>::from(Sha256::digest(&data)) != digest { bail!("stored record checksum mismatch"); }
    Ok(data)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    name.into()
}
/// `<name>.json.z`
pub fn packed_path(json: &Path) -> PathBuf { with_suffix(json, ".z") }

/// The compressed form of a JSON file; `None` when it stays plain.
pub fn pack_json(json: &[u8], level: Option<u32>) -> Option<Vec<u8>> {
    if json.len() < PLAIN_JSON_BELOW { return None; }
    pack(&seal(JSON_MAGIC, json), level)
}
pub fn is_packed_json(bytes: &[u8]) -> bool { is_packed(bytes) && bytes[KIND_BYTE] == JSON_MAGIC[KIND_BYTE].to_ascii_lowercase() }
/// JSON text from the bytes of either form.
pub fn json_text(bytes: &[u8]) -> Result<Cow<'_, [u8]>> {
    if is_packed_json(bytes) { open(bytes, JSON_MAGIC, MAX_UNPACKED) } else { Ok(Cow::Borrowed(bytes)) }
}

/// Write bytes from `pack_json` (or the plain text) as the JSON file `json`.
/// Only one form is ever the current file; the previous one becomes `.bak`.
pub fn publish_json(json: &Path, bytes: &[u8], durability: Durability) -> Result<()> {
    let packed = packed_path(json);
    if is_packed_json(bytes) { publish(&packed, Some(json), json, bytes, durability) }
    else { publish(json, Some(&packed), json, bytes, durability) }
}
pub fn write_json(json: &Path, text: &[u8], durability: Durability) -> Result<()> {
    match pack_json(text, level()) {
        Some(bytes) => publish_json(json, &bytes, durability),
        None => publish_json(json, text, durability),
    }
}

/// Is there a JSON file `json`, in any form, or the backup of one whose
/// replacement was interrupted?
pub fn json_exists(json: &Path) -> bool {
    let packed = packed_path(json);
    json.is_file() || packed.is_file() || with_suffix(&packed, ".bak").is_file() || with_suffix(json, ".bak").is_file()
}

fn read_form(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let text = json_text(&bytes).with_context(|| format!("unpack {}", path.display()))?.into_owned();
    serde_json::from_slice::<serde::de::IgnoredAny>(&text).with_context(|| format!("parse {}", path.display()))?;
    Ok(text)
}

/// The JSON text of `json`. A damaged or missing file is recovered from the
/// interrupted new version or the backup.
pub fn read_json(json: &Path) -> Result<Vec<u8>> {
    let packed = packed_path(json);
    let mut failure = None;
    for path in [json, &packed] {
        if !path.is_file() { continue; }
        match read_form(path) {
            Ok(text) => return Ok(text),
            Err(error) => failure = Some(error),
        }
    }
    // An unfinished new version counts only between the two renames of a save.
    let tried = if failure.is_none() { &[".tmp", ".bak"][..] } else { &[".bak"] };
    for suffix in tried {
        for path in [with_suffix(&packed, suffix), with_suffix(json, suffix)] {
            if let Some(text) = path.is_file().then(|| read_form(&path).ok()).flatten() {
                tracing::warn!(path = %path.display(), reason = %failure.as_ref().map_or("the file is missing".into(), |e| format!("{e:#}")),
                    "using the recovery copy of a stored World file");
                return Ok(text);
            }
        }
    }
    Err(failure.unwrap_or_else(|| anyhow::anyhow!("{} does not exist", json.display())))
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CompactReport { pub files: usize, pub converted: usize, pub failed: usize, pub bytes_before: u64, pub bytes_after: u64 }

/// Bring every stored file below `roots` to the current level. Safe while
/// Worlds run: a file is replaced under `io` (the lock of the storage
/// thread) and only when nobody changed it since it was read.
pub fn compact(roots: &[PathBuf], io: &Mutex<()>) -> Result<CompactReport> {
    let Some(level) = level() else { bail!("storage.world_compress is off; there is nothing to compact") };
    let mut files = Vec::new();
    for root in roots { if root.is_dir() { collect(root, &mut files)?; } }
    let next = AtomicUsize::new(0);
    let total = Mutex::new(CompactReport { files: files.len(), ..Default::default() });
    // Half the cores, so running Worlds keep the rest.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
    std::thread::scope(|scope| for _ in 0..threads {
        scope.spawn(|| while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let result = compact_file(path, level, io);
            let Ok(mut total) = total.lock() else { return; };
            match result {
                Ok((before, after)) => {
                    total.bytes_before += before; total.bytes_after += after;
                    total.converted += usize::from(before != after);
                }
                Err(error) => {
                    total.failed += 1;
                    tracing::warn!(path = %path.display(), error = %format!("{error:#}"), "stored file left as it is");
                }
            }
        });
    });
    Ok(total.into_inner().map_err(|_| anyhow::anyhow!("compact worker panicked"))?)
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory).with_context(|| format!("scan {}", directory.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // `.name.create-…`: a World that is still being made.
        if name.starts_with('.') { continue; }
        if entry.file_type()?.is_dir() { collect(&entry.path(), files)?; continue; }
        let stored = name.strip_suffix(".bak").unwrap_or(&name);
        if [".w2s", ".json", ".json.z"].iter().any(|end| stored.ends_with(end)) { files.push(entry.path()); }
    }
    Ok(())
}

/// How strongly a compressed record is packed (the FLEVEL bits of zlib).
fn strength(record: &[u8]) -> u8 { record.get(HEADER_BYTES + 1).map_or(0, |flags| flags >> 6) }

/// (size before, size after)
fn compact_file(path: &Path, level: u32, io: &Mutex<()>) -> Result<(u64, u64)> {
    let stamp = |path: &Path| -> Result<(u64, SystemTime)> { let m = fs::metadata(path)?; Ok((m.len(), m.modified()?)) };
    // Replaced or removed since the scan: the newer file is already right.
    let Ok(before) = stamp(path) else { return Ok((0, 0)); };
    let unchanged = Ok((before.0, before.0));
    let Ok(old) = fs::read(path) else { return Ok((0, 0)); };
    let name = path.to_string_lossy();
    let plain_json = name.ends_with(".json") || name.ends_with(".json.bak");
    let new = if plain_json {
        if old.len() < PLAIN_JSON_BELOW { return unchanged; }
        serde_json::from_slice::<serde::de::IgnoredAny>(&old).context("not valid JSON")?;
        pack_json(&old, Some(level))
    } else {
        let mut magic: [u8; 8] = old.get(..8).context("shorter than its header")?.try_into()?;
        magic[KIND_BYTE] = magic[KIND_BYTE].to_ascii_uppercase();
        if is_packed(&old) && strength(&old) >= strength(&pack(&seal(&magic, b""), Some(level)).unwrap_or_default()) { return unchanged; }
        let data = open(&old, &magic, MAX_UNPACKED)?;
        pack(&seal(&magic, &data), Some(level))
    };
    let Some(new) = new.filter(|new| new.len() < old.len()) else { return unchanged; };
    // `X.json` -> `X.json.z`, `X.json.bak` -> `X.json.z.bak`, others in place.
    let target = match name.strip_suffix(".json.bak") {
        Some(stem) => PathBuf::from(format!("{stem}.json.z.bak")),
        None if plain_json => packed_path(path),
        None => path.to_path_buf(),
    };
    let temporary = with_suffix(&target, ".compact");
    let written = (|| -> Result<bool> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&new)?;
        file.sync_all()?;
        drop(file);
        let _io = io.lock().map_err(|_| anyhow::anyhow!("storage I/O lock poisoned"))?;
        if stamp(path).ok() != Some(before) || (target != *path && target.exists()) { return Ok(false); }
        fs::rename(&temporary, &target)?;
        // Until this is gone both hold the same data and the plain one is read.
        if target != *path { fs::remove_file(path)?; }
        Ok(true)
    })();
    if !matches!(written, Ok(true)) { let _ = fs::remove_file(&temporary); }
    Ok((before.0, if written? { new.len() as u64 } else { before.0 }))
}

#[cfg(test)]
mod tests {
    use super::*;
    const KIND: &[u8; 8] = b"FLXW2S\0\x01";
    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("flux-packed-{name}-{}-{}", crate::runtime::process_id(),
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&root).unwrap();
        root
    }
    fn big(tag: &str) -> Vec<u8> { format!("{{\"tag\":\"{tag}\",\"pad\":\"{}\"}}", "x".repeat(9000)).into_bytes() }

    #[test]
    fn both_forms_open_and_damage_is_found() {
        let data = vec![7u8; 32_000];
        let plain = seal(KIND, &data);
        for level in [1, 6, 9] {
            let packed = pack(&plain, Some(level)).unwrap();
            assert!(packed.len() < 1000);
            assert_eq!(&*open(&packed, KIND, 32_000).unwrap(), &data[..]);
            assert_eq!(&*unpack(&packed, 32_000).unwrap(), &plain[..]);
            assert!(pack(&packed, Some(level)).is_none());
            assert!(open(&packed, KIND, 31_999).is_err());
            assert!(open(&packed, JSON_MAGIC, 32_000).is_err());
            assert!(open(&packed[..packed.len() / 2], KIND, 32_000).is_err());
            let mut lying = packed.clone();
            lying[15] ^= 1;
            assert!(open(&lying, KIND, 64_000).is_err());
        }
        assert!(pack(&plain, None).is_none());
        let mut damaged = plain.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(open(&damaged, KIND, 32_000).is_err());
    }

    #[test]
    fn json_has_one_current_form_and_survives_every_interrupted_save() {
        let root = root("forms");
        let json = root.join("Objects.json");
        let packed = packed_path(&json);
        let save = |text: &[u8], level| publish_json(&json, pack_json(text, level).as_deref().unwrap_or(text), Durability::Os).unwrap();
        assert!(!json_exists(&json) && read_json(&json).is_err());
        save(b"{}", Some(6));
        assert!(json.is_file() && !packed.exists());
        save(&big("a"), Some(6));
        assert!(!json.exists() && packed.is_file());
        assert_eq!(read_json(&json).unwrap(), big("a"));
        save(&big("b"), Some(6));
        save(&big("c"), None);
        assert!(json.is_file() && !packed.exists());
        save(&big("d"), Some(1));
        assert_eq!(read_json(&json).unwrap(), big("d"));
        // Exactly one backup, the previous version.
        assert!(root.join("Objects.json.bak").is_file() && !root.join("Objects.json.z.bak").exists());
        // Killed between the renames: the new version, else the backup.
        fs::rename(&packed, root.join("Objects.json.z.tmp")).unwrap();
        assert!(json_exists(&json));
        assert_eq!(read_json(&json).unwrap(), big("d"));
        fs::write(root.join("Objects.json.z.tmp"), b"half").unwrap();
        assert_eq!(read_json(&json).unwrap(), big("c"));
        // A damaged current file is replaced by the backup, never by a stale .tmp.
        fs::write(&packed, b"FLXW2j garbage").unwrap();
        assert_eq!(read_json(&json).unwrap(), big("c"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compact_converts_old_files_once_and_skips_bad_ones() {
        let root = root("compact");
        set_level(Some(6));
        fs::create_dir_all(root.join("sectors")).unwrap();
        fs::write(root.join("Objects.json"), big("now")).unwrap();
        fs::write(root.join("Objects.json.bak"), big("old")).unwrap();
        fs::write(root.join("Properties.json"), b"{}").unwrap();
        fs::write(root.join("Broken.json"), vec![b'x'; 9000]).unwrap();
        let data = (0..32_000u32).map(|i| (i / 97 % 13) as u8).collect::<Vec<_>>();
        fs::write(root.join("sectors/0_0.w2s"), pack(&seal(KIND, &data), Some(1)).unwrap()).unwrap();
        fs::write(root.join("sectors/0_1.w2s"), seal(KIND, &data)).unwrap();
        let io = Mutex::new(());
        let first = compact(&[root.clone()], &io).unwrap();
        assert_eq!((first.files, first.failed), (6, 1));
        assert!(first.converted >= 3 && first.bytes_after < first.bytes_before);
        assert!(!root.join("Objects.json").exists() && root.join("Objects.json.z.bak").is_file());
        assert_eq!(read_json(&root.join("Objects.json")).unwrap(), big("now"));
        for sector in ["sectors/0_0.w2s", "sectors/0_1.w2s"] {
            assert_eq!(&*open(&fs::read(root.join(sector)).unwrap(), KIND, 32_000).unwrap(), &data[..]);
        }
        assert_eq!(fs::read(root.join("Broken.json")).unwrap().len(), 9000);
        assert_eq!(compact(&[root.clone()], &io).unwrap().converted, 0);
        fs::remove_dir_all(root).unwrap();
    }
}
