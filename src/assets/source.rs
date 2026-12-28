use crate::assets::{
    datastream::{DataReader, DataWriter},
    json::{object_or_empty, parse_starbound_json},
    path::{asset_path_from_relative, extension, normalize_asset_path, safe_output_path},
    vanilla_map::vanilla_string_map_indices,
};
use anyhow::{bail, Context, Result};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(not(any(unix, windows)))]
use std::io::{Read, Seek, SeekFrom};

const PACKED_MAGIC: &[u8; 8] = b"SBAsset6";
const INDEX_MAGIC: &[u8; 5] = b"INDEX";
const MAX_PACKED_ASSET_PATH_BYTES: usize = 16 * 1024;

pub trait AssetSource: Send + Sync {
    fn source_path(&self) -> &Path;
    fn metadata(&self) -> &Map<String, Value>;
    fn asset_paths(&self) -> &[String];
    fn read(&self, path: &str) -> Result<Vec<u8>>;
    fn size(&self, path: &str) -> Result<u64>;
}

pub type AssetSourceRef = Arc<dyn AssetSource>;

#[derive(Debug)]
pub struct DirectoryAssetSource {
    root: PathBuf,
    metadata: Map<String, Value>,
    asset_paths: Vec<String>,
    files: BTreeMap<String, PathBuf>,
}

impl DirectoryAssetSource {
    pub fn open(root: impl Into<PathBuf>, ignore_patterns: &[String]) -> Result<Self> {
        let root = root.into();
        if !root.is_dir() {
            bail!("asset directory does not exist: {}", root.display());
        }
        let ignores = ignore_patterns
            .iter()
            .map(|pattern| RegexBuilder::new(pattern).case_insensitive(true).build().with_context(|| format!("invalid asset ignore regex '{pattern}'")))
            .collect::<Result<Vec<_>>>()?;

        let metadata = load_directory_metadata(&root)?;
        let mut files = BTreeMap::new();
        let mut visited = std::collections::HashSet::new();
        if let Ok(canonical) = fs::canonicalize(&root) { visited.insert(canonical); }
        scan_directory(&root, &root, &ignores, &mut files, &mut visited)?;
        let mut asset_paths = files.keys().cloned().collect::<Vec<_>>();
        asset_paths.sort();
        Ok(Self { root, metadata, asset_paths, files })
    }

    pub fn filesystem_path(&self, asset_path: &str) -> Result<&Path> {
        let canonical = normalize_asset_path(asset_path)?;
        self.files
            .get(&canonical)
            .map(PathBuf::as_path)
            .ok_or_else(|| anyhow::anyhow!("asset '{asset_path}' does not exist in {}", self.root.display()))
    }
}

impl AssetSource for DirectoryAssetSource {
    fn source_path(&self) -> &Path { &self.root }
    fn metadata(&self) -> &Map<String, Value> { &self.metadata }
    fn asset_paths(&self) -> &[String] { &self.asset_paths }
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let filesystem = self.filesystem_path(path)?;
        fs::read(filesystem).with_context(|| format!("read asset {} from {}", path, self.root.display()))
    }
    fn size(&self, path: &str) -> Result<u64> {
        let filesystem = self.filesystem_path(path)?;
        Ok(fs::metadata(filesystem)
            .with_context(|| format!("stat asset {} from {}", path, self.root.display()))?
            .len())
    }
}

fn load_directory_metadata(root: &Path) -> Result<Map<String, Value>> {
    for name in ["_metadata", ".metadata"] {
        let path = root.join(name);
        if path.is_file() {
            return object_or_empty(parse_starbound_json(
                &fs::read(&path).with_context(|| format!("read asset metadata {}", path.display()))?,
            )?)
            .with_context(|| format!("parse asset metadata {}", path.display()));
        }
    }
    Ok(Map::new())
}

fn scan_directory(
    root: &Path,
    current: &Path,
    ignores: &[Regex],
    output: &mut BTreeMap<String, PathBuf>,
    visited: &mut std::collections::HashSet<PathBuf>,
) -> Result<()> {
    let mut entries = fs::read_dir(current)
        .with_context(|| format!("scan asset directory {}", current.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let mut file_type = entry.file_type().with_context(|| format!("read asset entry type {}", path.display()))?;
        if file_type.is_symlink() {
            // Vanilla File::dirList stats entries, so symlinked files and
            // directories are part of the asset tree. Dangling links skip.
            match fs::metadata(&path) {
                Ok(metadata) => file_type = metadata.file_type(),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "dangling asset symlink skipped");
                    continue;
                }
            }
        }
        if file_type.is_dir() {
            // `visited` holds the directories on the current descent path:
            // a symlink back to an ancestor is a cycle (Vanilla would recurse
            // forever); the same directory linked twice is scanned twice,
            // exactly like Vanilla.
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !visited.insert(canonical.clone()) {
                tracing::warn!(path = %path.display(), "asset directory symlink cycle skipped");
                continue;
            }
            let scanned = scan_directory(root, &path, ignores, output, visited);
            visited.remove(&canonical);
            scanned?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let relative = path.strip_prefix(root).context("asset path escaped source root")?;
        let asset_path = match asset_path_from_relative(relative) {
            Ok(asset_path) => asset_path,
            Err(error) => {
                // Names with ':' / '?' or non-UTF-8 bytes can never be
                // addressed by an asset path; skip instead of failing the
                // whole source.
                tracing::warn!(path = %path.display(), %error, "asset file with unaddressable name skipped");
                continue;
            }
        };
        if asset_path.eq_ignore_ascii_case("/_metadata") || asset_path.eq_ignore_ascii_case("/.metadata") {
            continue;
        }
        if ignores.iter().any(|pattern| pattern.is_match(&asset_path)) {
            continue;
        }
        output.insert(asset_path, path);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PackedEntry {
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug)]
pub struct PackedAssetSource {
    path: PathBuf,
    file: File,
    metadata: Map<String, Value>,
    asset_paths: Vec<String>,
    entries: BTreeMap<String, PackedEntry>,
}

impl PackedAssetSource {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let file = File::open(&path).with_context(|| format!("open packed assets {}", path.display()))?;
        let file_length = file.metadata()?.len();
        let mut header = [0u8; 16];
        read_exact_at(&file, 0, &mut header)
            .with_context(|| format!("read packed asset header from {}", path.display()))?;
        if &header[..PACKED_MAGIC.len()] != PACKED_MAGIC {
            bail!("packed assets file format is not SBAsset6: {}", path.display());
        }
        let index_offset = u64::from_be_bytes(header[8..16].try_into().expect("8-byte slice"));
        if index_offset > file_length.saturating_sub(INDEX_MAGIC.len() as u64) {
            bail!("packed asset index offset {index_offset} is outside {}", path.display());
        }
        // Load the whole index with one read. Parsing it straight from the
        // File cost several syscalls per entry (VLQs are read byte by byte),
        // i.e. hundreds of thousands for the stock packed.pak.
        let index_length = usize::try_from(file_length - index_offset)
            .context("packed asset index is too large for this platform")?;
        let mut index_bytes = vec![0u8; index_length];
        read_exact_at(&file, index_offset, &mut index_bytes)
            .with_context(|| format!("read packed asset index from {}", path.display()))?;
        let mut reader = DataReader::new(std::io::Cursor::new(index_bytes));
        if reader.read_exact_bytes(INDEX_MAGIC.len())?.as_slice() != INDEX_MAGIC {
            bail!("packed asset index header is missing in {}", path.display());
        }
        // `PackedAssetSource::build` writes metadata as a native JsonObject
        // map container, not as a tagged Json value.
        let metadata = reader
            .read_json_object()
            .with_context(|| format!("read packed asset metadata from {}", path.display()))?;
        let entry_count = usize::try_from(reader.read_vlq_u64()?)
            .context("packed asset entry count exceeds usize")?;
        let mut entries = BTreeMap::new();
        let mut insertion_paths = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let raw_path = reader.read_string_limited(MAX_PACKED_ASSET_PATH_BYTES)?;
            let entry = PackedEntry { offset: reader.read_u64()?, size: reader.read_u64()? };
            // Vanilla accepts any index entry and only fails when that asset
            // is read. One odd entry must not make the whole pak unusable.
            let asset_path = match normalize_asset_path(&raw_path) {
                Ok(asset_path) => asset_path,
                Err(error) => {
                    tracing::warn!(asset = %raw_path, source = %path.display(), %error, "unaddressable packed asset path skipped");
                    continue;
                }
            };
            let in_file = entry.offset.checked_add(entry.size).is_some_and(|end| end <= file_length);
            if !in_file {
                tracing::warn!(asset = %asset_path, source = %path.display(), "packed asset range lies outside the file; skipped");
                continue;
            }
            use std::collections::btree_map::Entry as BTreeEntry;
            match entries.entry(asset_path.clone()) {
                BTreeEntry::Vacant(slot) => {
                    slot.insert(entry);
                    insertion_paths.push(asset_path);
                }
                BTreeEntry::Occupied(_) => {
                    // Native DataStream::readMapContainer inserts into a
                    // StringMap. Duplicate serialized paths keep the first
                    // entry and do not make an otherwise readable pak fatal.
                    tracing::debug!(asset = %asset_path, source = %path.display(), "duplicate packed asset index path ignored using Vanilla first-definition-wins semantics");
                }
            }
        }
        let asset_paths = vanilla_string_map_indices(
            insertion_paths.iter().map(String::as_str),
        )
        .into_iter()
        .map(|index| insertion_paths[index].clone())
        .collect();
        Ok(Self { path, file, metadata, asset_paths, entries })
    }

    pub fn entry(&self, path: &str) -> Result<PackedEntry> {
        let canonical = normalize_asset_path(path)?;
        self.entries
            .get(&canonical)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("asset '{path}' does not exist in {}", self.path.display()))
    }
}

impl AssetSource for PackedAssetSource {
    fn source_path(&self) -> &Path { &self.path }
    fn metadata(&self) -> &Map<String, Value> { &self.metadata }
    fn asset_paths(&self) -> &[String] { &self.asset_paths }
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let entry = self.entry(path)?;
        let length = usize::try_from(entry.size).context("packed asset is too large for this platform")?;
        let mut bytes = vec![0u8; length];
        read_exact_at(&self.file, entry.offset, &mut bytes)
            .with_context(|| format!("read packed asset '{path}' from {}", self.path.display()))?;
        Ok(bytes)
    }
    fn size(&self, path: &str) -> Result<u64> { Ok(self.entry(path)?.size) }
}

#[cfg(unix)]
fn read_exact_at(file: &File, mut offset: u64, mut output: &mut [u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !output.is_empty() {
        let read = file.read_at(output, offset)?;
        if read == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "packed asset ended early"));
        }
        offset = offset.saturating_add(read as u64);
        output = &mut output[read..];
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut offset: u64, mut output: &mut [u8]) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !output.is_empty() {
        let read = file.seek_read(output, offset)?;
        if read == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "packed asset ended early"));
        }
        offset = offset.saturating_add(read as u64);
        output = &mut output[read..];
    }
    Ok(())
}

#[cfg(target_os = "wasi")]
use crate::jvmcompat::read_exact_at;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct AssetPackerConfig {
    #[serde(rename = "globalIgnore")]
    pub global_ignore: Vec<String>,
    #[serde(rename = "serverIgnore")]
    pub server_ignore: Vec<String>,
    #[serde(rename = "extensionOrdering")]
    pub extension_ordering: Vec<String>,
}

impl AssetPackerConfig {
    pub fn from_file(path: &Path) -> Result<Self> {
        let value = parse_starbound_json(&fs::read(path).with_context(|| format!("read packer config {}", path.display()))?)?;
        serde_json::from_value(value).with_context(|| format!("decode packer config {}", path.display()))
    }
}

pub fn pack_directory(
    source_directory: &Path,
    output_file: &Path,
    config: &AssetPackerConfig,
    server_mode: bool,
    verbose: bool,
) -> Result<PackedAssetSummary> {
    let mut ignores = config.global_ignore.clone();
    if server_mode {
        ignores.extend(config.server_ignore.iter().cloned());
    }
    let source = DirectoryAssetSource::open(source_directory, &ignores)?;
    let mut paths = source.asset_paths().to_vec();
    let mut extension_order = BTreeMap::new();
    for (index, extension) in config.extension_ordering.iter().enumerate() {
        extension_order.entry(extension.to_lowercase()).or_insert(index);
    }
    paths.sort_by(|left, right| {
        let left_rank = extension_order.get(&extension(left).to_lowercase()).copied().unwrap_or(extension_order.len());
        let right_rank = extension_order.get(&extension(right).to_lowercase()).copied().unwrap_or(extension_order.len());
        left_rank.cmp(&right_rank).then_with(|| left.to_lowercase().cmp(&right.to_lowercase()))
    });

    if let Some(parent) = output_file.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create packed asset directory {}", parent.display()))?;
    }
    let temporary = output_file.with_extension(format!(
        "{}.flux-tmp-{}",
        output_file.extension().and_then(|value| value.to_str()).unwrap_or("pak"),
        crate::runtime::process_id()
    ));
    let mut temporary_guard = TemporaryOutput::new(temporary.clone());
    let file = OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&temporary)
        .with_context(|| format!("create packed assets {}", temporary.display()))?;
    // Buffered: the index is thousands of small writes.
    let mut writer = DataWriter::new(std::io::BufWriter::with_capacity(1 << 20, file));
    writer.write_bytes(PACKED_MAGIC)?;
    writer.write_u64(0)?;

    let mut entries = Vec::with_capacity(paths.len());
    let mut total_payload_bytes = 0u64;
    for (index, asset_path) in paths.iter().enumerate() {
        let bytes = source.read(asset_path)?;
        let offset = writer.position()?;
        writer.write_bytes(&bytes)?;
        total_payload_bytes = total_payload_bytes.saturating_add(bytes.len() as u64);
        entries.push((asset_path.clone(), PackedEntry { offset, size: bytes.len() as u64 }));
        if verbose {
            eprintln!("[{}/{}] {}", index + 1, paths.len(), asset_path);
        }
    }

    let index_offset = writer.position()?;
    writer.write_bytes(INDEX_MAGIC)?;
    writer.write_parsed_json_object(source.metadata())?;
    writer.write_vlq_u64(entries.len() as u64)?;
    for index in vanilla_string_map_indices(entries.iter().map(|(asset_path, _)| asset_path.as_str())) {
        let (asset_path, entry) = &entries[index];
        writer.write_string(asset_path)?;
        writer.write_u64(entry.offset)?;
        writer.write_u64(entry.size)?;
    }
    writer.seek(PACKED_MAGIC.len() as u64)?;
    writer.write_u64(index_offset)?;
    writer.flush()?;
    let file = writer.into_inner().into_inner()
        .map_err(|error| anyhow::anyhow!("flush packed assets {}: {}", temporary.display(), error.error()))?;
    file.sync_all().with_context(|| format!("sync packed assets {}", temporary.display()))?;

    commit_temporary_file(&temporary, output_file)?;
    temporary_guard.commit();
    let output_bytes = fs::metadata(output_file)?.len();
    Ok(PackedAssetSummary { files: entries.len(), payload_bytes: total_payload_bytes, output_bytes })
}


struct TemporaryOutput {
    path: PathBuf,
    committed: bool,
}

impl TemporaryOutput {
    fn new(path: PathBuf) -> Self { Self { path, committed: false } }
    fn commit(&mut self) { self.committed = true; }
}

impl Drop for TemporaryOutput {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(not(windows))]
fn commit_temporary_file(temporary: &Path, output: &Path) -> Result<()> {
    fs::rename(temporary, output)
        .with_context(|| format!("commit packed assets {}", output.display()))
}

#[cfg(windows)]
fn commit_temporary_file(temporary: &Path, output: &Path) -> Result<()> {
    let backup = output.with_extension(format!(
        "{}.flux-backup-{}",
        output.extension().and_then(|value| value.to_str()).unwrap_or("pak"),
        crate::runtime::process_id()
    ));
    let had_output = output.exists();
    if had_output {
        if backup.exists() {
            fs::remove_file(&backup).with_context(|| format!("remove stale asset backup {}", backup.display()))?;
        }
        fs::rename(output, &backup).with_context(|| format!("backup existing packed assets {}", output.display()))?;
    }
    match fs::rename(temporary, output) {
        Ok(()) => {
            if had_output {
                let _ = fs::remove_file(&backup);
            }
            Ok(())
        }
        Err(error) => {
            if had_output {
                let _ = fs::rename(&backup, output);
            }
            Err(error).with_context(|| format!("commit packed assets {}", output.display()))
        }
    }
}

pub fn unpack_file(input_file: &Path, output_directory: &Path, verbose: bool) -> Result<PackedAssetSummary> {
    let source = PackedAssetSource::open(input_file)?;
    fs::create_dir_all(output_directory).with_context(|| format!("create unpack directory {}", output_directory.display()))?;

    // Plan: resolve output paths, then extract in pak offset order so reads
    // are sequential instead of jumping around in hash-map order.
    let mut jobs = Vec::with_capacity(source.asset_paths().len());
    let mut directories = std::collections::BTreeSet::new();
    for asset_path in source.asset_paths() {
        let entry = source.entry(asset_path)?;
        let output = match safe_output_path(output_directory, asset_path) {
            Ok(output) => output,
            Err(error) => {
                // Native would concatenate the path directly. Flux refuses
                // traversal/invalid paths but keeps extracting safe entries.
                tracing::warn!(asset = %asset_path, source = %input_file.display(), %error, "unsafe packed asset path skipped");
                continue;
            }
        };
        if let Some(parent) = output.parent() {
            directories.insert(parent.to_path_buf());
        }
        jobs.push((entry, asset_path.as_str(), output));
    }
    jobs.sort_by_key(|(entry, _, _)| entry.offset);
    for directory in &directories {
        fs::create_dir_all(directory).with_context(|| format!("create unpack directory {}", directory.display()))?;
    }

    // Many small files: writing is the bottleneck, so spread contiguous
    // offset ranges over a few threads (positional reads share the File).
    let workers = std::thread::available_parallelism().map_or(4, usize::from).clamp(1, 8);
    let chunk = jobs.len().div_ceil(workers).max(1);
    let total = jobs.len();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let results = std::thread::scope(|scope| {
        let handles = jobs.chunks(chunk).map(|jobs| {
            let source = &source;
            let done = &done;
            scope.spawn(move || -> Result<(usize, u64)> {
                let mut files = 0usize;
                let mut bytes_written = 0u64;
                for (entry, asset_path, output) in jobs {
                    let length = match usize::try_from(entry.size) {
                        Ok(length) => length,
                        Err(_) => {
                            tracing::warn!(asset = %asset_path, "packed asset too large for this platform; continuing");
                            continue;
                        }
                    };
                    let mut bytes = vec![0u8; length];
                    if let Err(error) = read_exact_at(&source.file, entry.offset, &mut bytes) {
                        // Vanilla catches an AssetSourceException for one
                        // unreadable entry and continues with the rest.
                        tracing::warn!(asset = %asset_path, source = %source.path.display(), %error, "could not read packed asset; continuing");
                        continue;
                    }
                    fs::write(output, &bytes).with_context(|| format!("write unpacked asset {}", output.display()))?;
                    files += 1;
                    bytes_written = bytes_written.saturating_add(bytes.len() as u64);
                    if verbose {
                        let index = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        eprintln!("[{index}/{total}] {asset_path}");
                    }
                }
                Ok((files, bytes_written))
            })
        }).collect::<Vec<_>>();
        handles.into_iter()
            .map(|handle| handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("asset unpack worker panicked"))))
            .collect::<Vec<_>>()
    });
    let mut extracted_files = 0usize;
    let mut payload_bytes = 0u64;
    for result in results {
        let (files, bytes) = result?;
        extracted_files += files;
        payload_bytes = payload_bytes.saturating_add(bytes);
    }
    if !source.metadata().is_empty() {
        fs::write(
            output_directory.join("_metadata"),
            serde_json::to_vec_pretty(&Value::Object(source.metadata().clone()))?,
        )?;
    }
    Ok(PackedAssetSummary {
        files: extracted_files,
        payload_bytes,
        output_bytes: fs::metadata(input_file)?.len(),
    })
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct PackedAssetSummary {
    pub files: usize,
    pub payload_bytes: u64,
    pub output_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "flux-{name}-{}-{}",
            crate::runtime::process_id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ))
    }

    #[test]
    fn directory_metadata_parses_starbound_json() {
        let root = temporary_directory("directory-metadata");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("_metadata"),
            br#"{
                // Starbound-style comment
                "name": "fixture",
                "priority": 7
            }"#,
        )
        .unwrap();

        let source = DirectoryAssetSource::open(&root, &[]).unwrap();
        assert_eq!(source.metadata().get("name"), Some(&json!("fixture")));
        assert_eq!(source.metadata().get("priority"), Some(&json!(7)));
        let _ = fs::remove_dir_all(root);
    }


    #[test]
    fn directory_and_packed_sources_use_exact_case_paths() {
        let root = temporary_directory("asset-path-case");
        fs::create_dir_all(root.join("Objects")).unwrap();
        fs::write(root.join("Objects/Chair.object"), b"chair").unwrap();

        let directory = DirectoryAssetSource::open(&root, &[]).unwrap();
        assert_eq!(directory.read("/Objects/Chair.object").unwrap(), b"chair");
        assert!(directory.read("/objects/chair.object").is_err());

        let output = root.with_extension("pak");
        pack_directory(&root, &output, &AssetPackerConfig::default(), false, false).unwrap();
        let packed = PackedAssetSource::open(&output).unwrap();
        assert_eq!(packed.read("/Objects/Chair.object").unwrap(), b"chair");
        assert!(packed.read("/objects/chair.object").is_err());

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_file(output);
    }

    #[test]
    fn duplicate_packed_index_paths_keep_first_entry() {
        let root = temporary_directory("duplicate-packed-index");
        fs::create_dir_all(&root).unwrap();
        let output = root.join("duplicate.pak");
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&output)
            .unwrap();
        let mut writer = DataWriter::new(file);
        writer.write_bytes(PACKED_MAGIC).unwrap();
        writer.write_u64(0).unwrap();
        let first_offset = writer.position().unwrap();
        writer.write_bytes(b"first").unwrap();
        let second_offset = writer.position().unwrap();
        writer.write_bytes(b"second").unwrap();
        let index_offset = writer.position().unwrap();
        writer.write_bytes(INDEX_MAGIC).unwrap();
        writer.write_json_object(&Map::new()).unwrap();
        writer.write_vlq_u64(2).unwrap();
        writer.write_string("/duplicate.txt").unwrap();
        writer.write_u64(first_offset).unwrap();
        writer.write_u64(5).unwrap();
        writer.write_string("/duplicate.txt").unwrap();
        writer.write_u64(second_offset).unwrap();
        writer.write_u64(6).unwrap();
        writer.seek(PACKED_MAGIC.len() as u64).unwrap();
        writer.write_u64(index_offset).unwrap();
        writer.flush().unwrap();

        let packed = PackedAssetSource::open(&output).unwrap();
        assert_eq!(packed.asset_paths(), &["/duplicate.txt".to_owned()]);
        assert_eq!(packed.read("/duplicate.txt").unwrap(), b"first");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn packed_metadata_uses_native_json_object_iteration_order() {
        let root = temporary_directory("asset-metadata-order");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("_metadata"), br#"{"a":1,"i":2}"#).unwrap();
        fs::write(root.join("empty.config"), b"{}").unwrap();
        let output = root.with_extension("pak");
        pack_directory(&root, &output, &AssetPackerConfig::default(), false, false).unwrap();

        let mut file = File::open(&output).unwrap();
        let mut reader = DataReader::new(&mut file);
        assert_eq!(reader.read_exact_bytes(PACKED_MAGIC.len()).unwrap().as_slice(), PACKED_MAGIC);
        let index_offset = reader.read_u64().unwrap();
        reader.seek(index_offset).unwrap();
        assert_eq!(reader.read_exact_bytes(INDEX_MAGIC.len()).unwrap().as_slice(), INDEX_MAGIC);
        assert_eq!(reader.read_vlq_u64().unwrap(), 2);
        assert_eq!(reader.read_string().unwrap(), "i");

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_file(output);
    }

    #[test]
    fn pack_unpack_preserves_asset_payload_bytes() {
        let root = temporary_directory("asset-roundtrip");
        fs::create_dir_all(root.join("binary")).unwrap();
        fs::write(root.join("_metadata"), br#"{"name":"roundtrip"}"#).unwrap();
        let binary = (0u8..=255).collect::<Vec<_>>();
        fs::write(root.join("binary/all-bytes.bin"), &binary).unwrap();
        fs::write(root.join("empty.asset"), b"").unwrap();

        let output = root.with_extension("pak");
        let unpacked = root.with_extension("unpacked");
        pack_directory(&root, &output, &AssetPackerConfig::default(), false, false).unwrap();
        unpack_file(&output, &unpacked, false).unwrap();

        assert_eq!(fs::read(unpacked.join("binary/all-bytes.bin")).unwrap(), binary);
        assert!(fs::read(unpacked.join("empty.asset")).unwrap().is_empty());

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(unpacked);
        let _ = fs::remove_file(output);
    }

    #[test]
    fn packs_and_reads_sbasset6() {
        let root = temporary_directory("asset-pack");
        fs::create_dir_all(root.join("objects")).unwrap();
        // Ten metadata entries reproduce the real-game case that the old
        // tagged-JSON reader misread as the nonexistent type 9.
        fs::write(
            root.join("_metadata"),
            br#"{"name":"fixture","priority":1,"a":1,"b":2,"c":3,"d":4,"e":5,"f":6,"g":7,"h":8}"#,
        )
        .unwrap();
        fs::write(root.join("objects/test.config"), br#"{"value":42}"#).unwrap();
        let output = root.with_extension("pak");
        pack_directory(&root, &output, &AssetPackerConfig::default(), false, false).unwrap();
        let packed = PackedAssetSource::open(&output).unwrap();
        assert_eq!(packed.metadata().get("name"), Some(&json!("fixture")));
        assert_eq!(packed.read("/objects/test.config").unwrap(), br#"{"value":42}"#);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_file(output);
    }
}
