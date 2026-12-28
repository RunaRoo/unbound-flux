use crate::assets::{
    json::{apply_patch, parse_starbound_json, PatchTestFailure},
    path::{extension, lookup_key, AssetReference},
    star_json::query_star_json,
    source::{AssetSourceRef, DirectoryAssetSource, PackedAssetSource},
    vanilla_map::vanilla_case_insensitive_string_map_indices,
};
use anyhow::{bail, Context, Result};
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

#[derive(Debug, Clone)]
pub struct AssetDatabaseOptions {
    pub path_ignore: Vec<String>,
    pub digest_ignore: Vec<String>,
    pub strict_dependencies: bool,
    pub cache_json: bool,
    pub maximum_json_cache_entries: usize,
}

impl Default for AssetDatabaseOptions {
    fn default() -> Self {
        Self {
            path_ignore: Vec::new(),
            digest_ignore: Vec::new(),
            strict_dependencies: true,
            cache_json: true,
            maximum_json_cache_entries: 4096,
        }
    }
}

#[derive(Clone)]
struct SourceCandidate {
    path: PathBuf,
    source: AssetSourceRef,
    name: Option<String>,
    priority: f32,
    requires: Vec<String>,
    includes: Vec<String>,
    discovery_order: usize,
}

#[derive(Clone)]
struct PatchSource {
    path: String,
    source: AssetSourceRef,
}

#[derive(Clone)]
struct AssetDescriptor {
    source_path: String,
    source: AssetSourceRef,
    patches: Vec<PatchSource>,
}

pub struct AssetDatabase {
    sources: Vec<SourceCandidate>,
    files: BTreeMap<String, AssetDescriptor>,
    asset_paths: Vec<String>,
    files_by_extension: BTreeMap<String, Vec<String>>,
    digest: [u8; 32],
    json_cache: RwLock<HashMap<String, Arc<Value>>>,
    cache_json: bool,
    maximum_json_cache_entries: usize,
}

impl AssetDatabase {
    pub fn discover(search_roots: &[PathBuf], options: AssetDatabaseOptions) -> Result<Self> {
        let candidates = discover_candidates(search_roots, &options.path_ignore)?;
        Self::from_candidates(candidates, options)
    }

    pub fn from_sources(sources: Vec<AssetSourceRef>, options: AssetDatabaseOptions) -> Result<Self> {
        let candidates = sources
            .into_iter()
            .enumerate()
            .map(|(discovery_order, source)| candidate_from_source(source, discovery_order))
            .collect::<Result<Vec<_>>>()?;
        Self::from_candidates(candidates, options)
    }

    fn from_candidates(candidates: Vec<SourceCandidate>, options: AssetDatabaseOptions) -> Result<Self> {
        if options.cache_json && options.maximum_json_cache_entries == 0 {
            bail!("maximum_json_cache_entries must be greater than zero when JSON caching is enabled");
        }
        let sources = order_candidates(candidates, options.strict_dependencies)?;
        let mut files: BTreeMap<String, AssetDescriptor> = BTreeMap::new();
        let mut insertion_paths = Vec::<String>::new();

        for candidate in &sources {
            for asset_path in candidate.source.asset_paths() {
                let key = lookup_key(asset_path)?;
                if asset_path.to_ascii_lowercase().ends_with(".patch") {
                    let target_key = key.trim_end_matches(".patch").to_owned();
                    if let Some(target) = files.get_mut(&target_key) {
                        target.patches.push(PatchSource {
                            path: asset_path.clone(),
                            source: candidate.source.clone(),
                        });
                    }
                }

                use std::collections::btree_map::Entry;
                match files.entry(key) {
                    Entry::Vacant(slot) => {
                        // CaseInsensitiveStringMap::operator[] retains the key
                        // spelling from the first insertion even when a later
                        // source overrides the descriptor value.
                        insertion_paths.push(asset_path.clone());
                        slot.insert(AssetDescriptor {
                            source_path: asset_path.clone(),
                            source: candidate.source.clone(),
                            patches: Vec::new(),
                        });
                    }
                    Entry::Occupied(mut slot) => {
                        let descriptor = slot.get_mut();
                        descriptor.source_path = asset_path.clone();
                        descriptor.source = candidate.source.clone();
                    }
                }
            }
        }

        // Assets::Assets iterates its CaseInsensitiveStringMap bucket order to
        // build m_filesByExtension. Database scan order is observable because
        // several Vanilla registries keep the first duplicate definition.
        let asset_paths = vanilla_case_insensitive_string_map_indices(
            insertion_paths.iter().map(String::as_str),
        )
        .into_iter()
        .map(|index| insertion_paths[index].clone())
        .collect::<Vec<_>>();

        let mut files_by_extension: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for asset_path in &asset_paths {
            files_by_extension
                .entry(extension(asset_path).to_lowercase())
                .or_default()
                .push(asset_path.clone());
        }

        let digest_patterns = options
            .digest_ignore
            .iter()
            .map(|pattern| RegexBuilder::new(pattern).case_insensitive(true).build().with_context(|| format!("invalid asset digest ignore regex '{pattern}'")))
            .collect::<Result<Vec<_>>>()?;
        let digest = compute_digest(&files, &digest_patterns)?;

        Ok(Self {
            sources,
            files,
            asset_paths,
            files_by_extension,
            digest,
            json_cache: RwLock::new(HashMap::new()),
            cache_json: options.cache_json,
            maximum_json_cache_entries: options.maximum_json_cache_entries,
        })
    }

    pub fn asset_exists(&self, path: &str) -> bool {
        AssetReference::parse(path)
            .ok()
            .and_then(|reference| lookup_key(&reference.base_path).ok())
            .is_some_and(|key| self.files.contains_key(&key))
    }

    pub fn source_count(&self) -> usize { self.sources.len() }
    pub fn asset_count(&self) -> usize { self.files.len() }
    pub fn digest(&self) -> [u8; 32] { self.digest }
    pub fn digest_hex(&self) -> String { self.digest.iter().map(|byte| format!("{byte:02x}")).collect() }

    pub fn source_summaries(&self) -> Vec<AssetSourceSummary> {
        self.sources
            .iter()
            .map(|source| AssetSourceSummary {
                path: source.path.display().to_string(),
                name: source.name.clone(),
                priority: source.priority,
                asset_count: source.source.asset_paths().len(),
                requires: source.requires.clone(),
                includes: source.includes.clone(),
            })
            .collect()
    }

    pub fn asset_paths(&self) -> Vec<String> {
        self.asset_paths.clone()
    }

    pub fn asset_source(&self, path: &str) -> Result<&Path> {
        let reference = AssetReference::parse(path)?;
        let descriptor = self.descriptor(&reference.base_path)?;
        Ok(descriptor.source.source_path())
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let reference = AssetReference::parse(path)?;
        if reference.sub_path.is_some() || !reference.directives.is_empty() {
            bail!("raw asset read requires a base path, got '{}'", reference.join());
        }
        let descriptor = self.descriptor(&reference.base_path)?;
        descriptor.source.read(&descriptor.source_path)
    }

    pub fn read_json(&self, path: &str) -> Result<Arc<Value>> {
        let reference = AssetReference::parse(path)?;
        if !reference.directives.is_empty() {
            bail!("JSON asset reference '{}' cannot contain image directives", reference.join());
        }
        let cache_key = reference.cache_key();
        if self.cache_json {
            if let Some(cached) = self
                .json_cache
                .read()
                .expect("asset JSON cache poisoned")
                .get(&cache_key)
            {
                return Ok(cached.clone());
            }
        }

        let top_level = self.read_top_level_json(&reference.base_path)?;
        let result = if let Some(sub_path) = &reference.sub_path {
            Arc::new(
                query_star_json(top_level.as_ref(), sub_path)
                    .with_context(|| format!("read JSON sub-path '{}'", reference.join()))?
                    .clone(),
            )
        } else {
            top_level
        };

        if self.cache_json {
            self.cache_json_value(cache_key, result.clone());
        }
        Ok(result)
    }

    /// Match Vanilla's `Assets::fetchJson`: an inline value is returned as-is,
    /// while a string is resolved as an asset reference relative to the source
    /// asset's directory.
    pub fn fetch_json(&self, source_asset_path: &str, value: &Value) -> Result<Arc<Value>> {
        match value {
            Value::String(reference) => {
                let resolved = AssetReference::relative_to(source_asset_path, reference)?;
                self.read_json(&resolved.join())
            }
            _ => Ok(Arc::new(value.clone())),
        }
    }

    fn read_top_level_json(&self, base_path: &str) -> Result<Arc<Value>> {
        let key = lookup_key(base_path)?;
        if self.cache_json {
            if let Some(cached) = self
                .json_cache
                .read()
                .expect("asset JSON cache poisoned")
                .get(&key)
            {
                return Ok(cached.clone());
            }
        }

        let descriptor = self
            .files
            .get(&key)
            .ok_or_else(|| anyhow::anyhow!("no such asset '{base_path}'"))?;
        let mut result = parse_starbound_json(&descriptor.source.read(&descriptor.source_path)?)
            .with_context(|| format!("parse JSON asset '{base_path}'"))?;

        for patch in &descriptor.patches {
            let patch_value = parse_starbound_json(&patch.source.read(&patch.path)?)
                .with_context(|| format!("parse patch asset '{}'", patch.path))?;
            let patch_sets = patch_operation_sets(&patch_value)
                .with_context(|| format!("decode patch asset '{}'", patch.path))?;
            for operations in patch_sets {
                match apply_patch(result.clone(), operations) {
                    Ok(patched) => result = patched,
                    Err(error) if error.downcast_ref::<PatchTestFailure>().is_some() => {
                        tracing::debug!(patch = %patch.path, target = %base_path, %error, "asset patch test did not match");
                    }
                    Err(error) => {
                        tracing::error!(patch = %patch.path, target = %base_path, %error, "asset patch failed");
                    }
                }
            }
        }

        let result = Arc::new(result);
        if self.cache_json {
            self.cache_json_value(key, result.clone());
        }
        Ok(result)
    }

    pub fn scan_suffix(&self, suffix: &str) -> Vec<String> {
        if let Some(extension) = suffix.strip_prefix('.').filter(|value| !value.contains('.')) {
            return self.files_by_extension.get(&extension.to_lowercase()).cloned().unwrap_or_default();
        }
        let suffix = suffix.to_lowercase();
        self.asset_paths
            .iter()
            .filter(|path| path.to_lowercase().ends_with(&suffix))
            .cloned()
            .collect()
    }

    pub fn scan(&self, prefix: &str, suffix: &str) -> Vec<String> {
        let prefix = prefix.to_lowercase();
        self.scan_suffix(suffix)
            .into_iter()
            .filter(|path| path.to_lowercase().starts_with(&prefix))
            .collect()
    }

    pub fn json_cache_entries(&self) -> usize {
        self.json_cache.read().expect("asset JSON cache poisoned").len()
    }

    pub fn maximum_json_cache_entries(&self) -> usize { self.maximum_json_cache_entries }

    fn cache_json_value(&self, key: String, value: Arc<Value>) {
        let mut cache = self.json_cache.write().expect("asset JSON cache poisoned");
        if !cache.contains_key(&key) && cache.len() >= self.maximum_json_cache_entries {
            let target = self.maximum_json_cache_entries / 2;
            let remove = cache.len().saturating_sub(target);
            let keys = cache.keys().take(remove).cloned().collect::<Vec<_>>();
            for key in keys { cache.remove(&key); }
        }
        cache.insert(key, value);
    }

    pub fn clear_json_cache(&self) {
        self.json_cache.write().expect("asset JSON cache poisoned").clear();
    }

    pub fn contains(&self, path: &str) -> bool { self.descriptor(path).is_ok() }

    fn descriptor(&self, path: &str) -> Result<&AssetDescriptor> {
        let key = lookup_key(path)?;
        self.files.get(&key).ok_or_else(|| anyhow::anyhow!("no such asset '{path}'"))
    }
}

fn patch_operation_sets(value: &Value) -> Result<Vec<&[Value]>> {
    let array = value.as_array().ok_or_else(|| anyhow::anyhow!("patch document must be an array"))?;
    if array.is_empty() {
        return Ok(Vec::new());
    }
    if array[0].is_object() {
        return Ok(vec![array.as_slice()]);
    }
    if array[0].is_array() {
        return array
            .iter()
            .map(|value| value.as_array().map(Vec::as_slice).ok_or_else(|| anyhow::anyhow!("patch set must be an array")))
            .collect();
    }
    bail!("patch document must contain operations or arrays of operations")
}

fn discover_candidates(search_roots: &[PathBuf], ignore_patterns: &[String]) -> Result<Vec<SourceCandidate>> {
    let mut candidates = Vec::new();
    let mut discovery_order = 0usize;
    for root in search_roots {
        if root.is_file() {
            if root.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extension.eq_ignore_ascii_case("pak")) {
                let source: AssetSourceRef = Arc::new(
                    PackedAssetSource::open(root)
                        .with_context(|| format!("open direct packed asset source {}", root.display()))?
                );
                candidates.push(candidate_from_source(source, discovery_order)?);
                discovery_order += 1;
            }
            continue;
        }
        if !root.is_dir() {
            tracing::info!(directory = %root.display(), "asset search root does not exist; skipping");
            continue;
        }

        // An unpacked Starbound source is itself a directory containing
        // `_metadata` (or the legacy `.metadata`). Treat it as one source rather
        // than incorrectly treating each top-level asset folder as a separate mod.
        if root.join("_metadata").is_file() || root.join(".metadata").is_file() {
            let source: AssetSourceRef = Arc::new(
                DirectoryAssetSource::open(root, ignore_patterns)
                    .with_context(|| format!("open direct directory asset source {}", root.display()))?
            );
            candidates.push(candidate_from_source(source, discovery_order)?);
            discovery_order += 1;
            continue;
        }

        let mut entries = std::fs::read_dir(root)
            .with_context(|| format!("scan asset search root {}", root.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name.starts_with('_') {
                continue;
            }
            let path = entry.path();
            let source: Option<AssetSourceRef> = if path.is_dir() {
                Some(Arc::new(
                    DirectoryAssetSource::open(&path, ignore_patterns)
                        .with_context(|| format!("open directory asset source {}", path.display()))?
                ))
            } else if path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extension.eq_ignore_ascii_case("pak")) {
                Some(Arc::new(
                    PackedAssetSource::open(&path)
                        .with_context(|| format!("open packed asset source {}", path.display()))?
                ))
            } else {
                None
            };
            if let Some(source) = source {
                candidates.push(candidate_from_source(source, discovery_order)?);
                discovery_order += 1;
            }
        }
    }
    Ok(candidates)
}

fn candidate_from_source(source: AssetSourceRef, discovery_order: usize) -> Result<SourceCandidate> {
    let metadata = source.metadata();
    let name = metadata.get("name").and_then(Value::as_str).map(str::to_owned);
    let priority = metadata.get("priority").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    if !priority.is_finite() {
        bail!("asset source priority is not finite: {}", source.source_path().display());
    }
    let requires = string_array(metadata.get("requires"), "requires", source.source_path())?;
    let includes = string_array(metadata.get("includes"), "includes", source.source_path())?;
    Ok(SourceCandidate {
        path: source.source_path().to_path_buf(),
        source,
        name,
        priority,
        requires,
        includes,
        discovery_order,
    })
}

fn string_array(value: Option<&Value>, field: &str, source: &Path) -> Result<Vec<String>> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(array)) => array
            .iter()
            .map(|value| value.as_str().map(str::to_owned).ok_or_else(|| anyhow::anyhow!("asset metadata field '{field}' contains a non-string in {}", source.display())))
            .collect(),
        Some(_) => bail!("asset metadata field '{field}' must be an array in {}", source.display()),
    }
}

fn order_candidates(candidates: Vec<SourceCandidate>, strict_dependencies: bool) -> Result<Vec<SourceCandidate>> {
    // Vanilla resolves duplicate metadata names in filesystem discovery order,
    // retaining the source with the highest priority (or the later source when
    // priorities are equal), and only then orders the surviving sources.
    let mut selected = Vec::<SourceCandidate>::new();
    let mut named_indices = BTreeMap::<String, usize>::new();
    for candidate in candidates {
        let Some(name) = candidate.name.clone() else {
            selected.push(candidate);
            continue;
        };
        if let Some(index) = named_indices.get(&name).copied() {
            if selected[index].priority <= candidate.priority {
                tracing::warn!(name, old = %selected[index].path.display(), new = %candidate.path.display(), "higher or equal priority asset source replaced a duplicate name");
                let mut replacement = candidate;
                // Native replaces the source object in its existing list slot,
                // so equal-priority ordering retains the first occurrence's slot.
                replacement.discovery_order = selected[index].discovery_order;
                selected[index] = replacement;
            } else {
                tracing::warn!(name, skipped = %candidate.path.display(), kept = %selected[index].path.display(), "lower priority duplicate asset source skipped");
            }
        } else {
            named_indices.insert(name, selected.len());
            selected.push(candidate);
        }
    }

    selected.sort_by(|left, right| {
        left.priority
            .partial_cmp(&right.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.discovery_order.cmp(&right.discovery_order))
    });

    // Metadata dependency names are case-sensitive in the native StringMap.
    let named = selected
        .iter()
        .enumerate()
        .filter_map(|(index, source)| source.name.as_ref().map(|name| (name.clone(), index)))
        .collect::<BTreeMap<_, _>>();
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut ordered_indices = Vec::new();

    fn visit(
        index: usize,
        selected: &[SourceCandidate],
        named: &BTreeMap<String, usize>,
        strict_dependencies: bool,
        visiting: &mut BTreeSet<usize>,
        visited: &mut BTreeSet<usize>,
        output: &mut Vec<usize>,
    ) -> Result<()> {
        if visited.contains(&index) {
            return Ok(());
        }
        if !visiting.insert(index) {
            bail!("asset dependencies form a cycle at {}", selected[index].path.display());
        }
        for include in &selected[index].includes {
            if let Some(dependency) = named.get(include) {
                visit(*dependency, selected, named, strict_dependencies, visiting, visited, output)?;
            }
        }
        for requirement in &selected[index].requires {
            if let Some(dependency) = named.get(requirement) {
                visit(*dependency, selected, named, strict_dependencies, visiting, visited, output)?;
            } else if strict_dependencies {
                bail!(
                    "asset source '{}' is missing required dependency '{}'",
                    selected[index].name.as_deref().unwrap_or("<unnamed>"),
                    requirement
                );
            } else {
                tracing::warn!(source = %selected[index].path.display(), requirement, "asset dependency is missing");
            }
        }
        visiting.remove(&index);
        visited.insert(index);
        output.push(index);
        Ok(())
    }

    for index in 0..selected.len() {
        visit(index, &selected, &named, strict_dependencies, &mut visiting, &mut visited, &mut ordered_indices)?;
    }
    Ok(ordered_indices.into_iter().map(|index| selected[index].clone()).collect())
}

fn compute_digest(files: &BTreeMap<String, AssetDescriptor>, ignore_patterns: &[Regex]) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    for (key, descriptor) in files {
        if ignore_patterns.iter().any(|pattern| pattern.is_match(key)) {
            continue;
        }
        hasher.update(key.as_bytes());
        let asset_size = i64::try_from(descriptor.source.size(&descriptor.source_path)?)
            .context("asset size exceeds Vanilla StreamOffset range")?;
        hasher.update(asset_size.to_be_bytes());
        for patch in &descriptor.patches {
            let patch_size = i64::try_from(patch.source.size(&patch.path)?)
                .context("patch size exceeds Vanilla StreamOffset range")?;
            hasher.update(patch_size.to_be_bytes());
        }
    }
    Ok(hasher.finalize().into())
}

#[derive(Debug, Clone, Serialize)]
pub struct AssetSourceSummary {
    pub path: String,
    pub name: Option<String>,
    pub priority: f32,
    pub asset_count: usize,
    pub requires: Vec<String>,
    pub includes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, time::{SystemTime, UNIX_EPOCH}};

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("flux-{name}-{}-{}", crate::runtime::process_id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()))
    }

    #[test]
    fn unpacked_source_root_is_not_split_into_top_level_directories() {
        let root = temp("direct-unpacked-source");
        fs::create_dir_all(root.join("objects/test")).unwrap();
        fs::create_dir_all(root.join("items/test")).unwrap();
        fs::write(root.join("_metadata"), r#"{"name":"base"}"#).unwrap();
        fs::write(root.join("objects/test/object.object"), r#"{"objectName":"test"}"#).unwrap();
        fs::write(root.join("items/test/item.item"), r#"{"itemName":"test"}"#).unwrap();

        let database = AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap();
        assert_eq!(database.source_count(), 1);
        assert!(database.asset_exists("/objects/test/object.object"));
        assert!(database.asset_exists("/items/test/item.item"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reads_json_subpaths_and_relative_references() {
        let root = temp("asset-json-reference");
        fs::create_dir_all(root.join("plants/oak")).unwrap();
        fs::write(root.join("_metadata"), r#"{"name":"base"}"#).unwrap();
        fs::write(
            root.join("plants/oak/tree.config"),
            r#"{"frames":[{"name":"trunk"}],"inline":{"value":9}}"#,
        )
        .unwrap();
        fs::write(
            root.join("plants/oak/consumer.config"),
            r#"{"external":"tree.config:frames[0]","inline":{"value":9}}"#,
        )
        .unwrap();

        let database = AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap();
        assert_eq!(
            *database.read_json("/plants/oak/tree.config:frames[0].name").unwrap(),
            json!("trunk")
        );
        let consumer = database.read_json("/plants/oak/consumer.config").unwrap();
        assert_eq!(
            *database.fetch_json("/plants/oak/consumer.config", &consumer["external"]).unwrap(),
            json!({"name":"trunk"})
        );
        assert_eq!(
            *database.fetch_json("/plants/oak/consumer.config", &consumer["inline"]).unwrap(),
            json!({"value":9})
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn scan_extension_uses_vanilla_case_insensitive_string_map_order() {
        let root = temp("asset-scan-order");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::create_dir_all(root.join("c")).unwrap();
        fs::create_dir_all(root.join("d")).unwrap();
        fs::create_dir_all(root.join("e")).unwrap();
        fs::write(root.join("_metadata"), r#"{"name":"base"}"#).unwrap();
        fs::write(root.join("a/one.dungeon"), b"{}").unwrap();
        fs::write(root.join("b/two.dungeon"), b"{}").unwrap();
        fs::write(root.join("c/three.dungeon"), b"{}").unwrap();
        fs::write(root.join("d/four.object"), b"{}").unwrap();
        fs::write(root.join("e/five.dungeon"), b"{}").unwrap();

        let database = AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap();
        assert_eq!(
            database.scan_suffix(".dungeon"),
            vec![
                "/b/two.dungeon".to_owned(),
                "/a/one.dungeon".to_owned(),
                "/e/five.dungeon".to_owned(),
                "/c/three.dungeon".to_owned(),
            ]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn case_insensitive_override_keeps_first_path_spelling() {
        let root = temp("asset-case-override");
        let base = root.join("base");
        let modded = root.join("modded");
        fs::create_dir_all(base.join("Data")).unwrap();
        fs::create_dir_all(modded.join("data")).unwrap();
        fs::write(base.join("_metadata"), r#"{"name":"base"}"#).unwrap();
        fs::write(base.join("Data/Test.config"), b"base").unwrap();
        fs::write(
            modded.join("_metadata"),
            r#"{"name":"modded","requires":["base"]}"#,
        )
        .unwrap();
        fs::write(modded.join("data/test.config"), b"modded").unwrap();

        let database = AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap();
        assert!(database.asset_paths().contains(&"/Data/Test.config".to_owned()));
        assert!(!database.asset_paths().contains(&"/data/test.config".to_owned()));
        assert_eq!(database.read("/DATA/TEST.CONFIG").unwrap(), b"modded");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn later_sources_override_and_patch_earlier_assets() {
        let root = temp("asset-db");
        let base = root.join("base");
        let modded = root.join("modded");
        fs::create_dir_all(base.join("data")).unwrap();
        fs::create_dir_all(modded.join("data")).unwrap();
        fs::write(base.join("_metadata"), r#"{"name":"base"}"#).unwrap();
        fs::write(base.join("data/test.config"), r#"{"value":1,"array":[1]}"#).unwrap();
        fs::write(modded.join("_metadata"), r#"{"name":"modded","requires":["base"]}"#).unwrap();
        fs::write(modded.join("data/test.config.patch"), r#"[{"op":"replace","path":"/value","value":2}]"#).unwrap();
        let database = AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap();
        assert_eq!(*database.read_json("/data/test.config").unwrap(), json!({"value":2,"array":[1]}));
        let _ = fs::remove_dir_all(root);
    }
}
