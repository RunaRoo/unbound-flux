use anyhow::{bail, Result};
use std::path::{Component, Path, PathBuf};

/// A parsed Starbound asset reference.
///
/// The base path identifies the actual asset file. JSON and image callers may
/// additionally use a `:sub.path[0]` selector, and image callers may append one
/// or more `?directive` segments. The base path is case-insensitive in the
/// asset database; sub-paths and directives retain their original case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReference {
    pub base_path: String,
    pub sub_path: Option<String>,
    pub directives: Vec<String>,
}

impl AssetReference {
    pub fn parse(path: &str) -> Result<Self> {
        let base_end = path.find(|character| character == ':' || character == '?').unwrap_or(path.len());
        let base_path = normalize_asset_path(&path[..base_end])?;
        let mut cursor = base_end;
        let bytes = path.as_bytes();
        let mut sub_path = None;
        let mut directives = Vec::new();

        if bytes.get(cursor) == Some(&b':') {
            cursor += 1;
            let end = path[cursor..]
                .find('?')
                .map(|offset| cursor + offset)
                .unwrap_or(path.len());
            if end > cursor {
                sub_path = Some(path[cursor..end].to_owned());
            }
            cursor = end;
        }

        while bytes.get(cursor) == Some(&b'?') {
            cursor += 1;
            let end = path[cursor..]
                .find('?')
                .map(|offset| cursor + offset)
                .unwrap_or(path.len());
            if end > cursor {
                directives.push(path[cursor..end].to_owned());
            }
            cursor = end;
        }

        if cursor != path.len() {
            bail!("invalid asset reference '{path}'");
        }

        Ok(Self {
            base_path,
            sub_path,
            directives,
        })
    }

    pub fn join(&self) -> String {
        let mut output = self.base_path.clone();
        if let Some(sub_path) = &self.sub_path {
            output.push(':');
            output.push_str(sub_path);
        }
        for directive in &self.directives {
            output.push('?');
            output.push_str(directive);
        }
        output
    }

    /// Resolve a possibly relative reference against the directory containing
    /// `source_path`, matching Vanilla's `AssetPath::relativeTo` behaviour.
    pub fn relative_to(source_path: &str, given_path: &str) -> Result<Self> {
        if given_path.starts_with('/') {
            return Self::parse(given_path);
        }

        // Vanilla accepts either an asset file or a directory as sourcePath.
        // Only the base component participates; a source sub-path/directive is
        // ignored by AssetPath::directory.
        let base_end = source_path
            .find(|character| character == ':' || character == '?')
            .unwrap_or(source_path.len());
        let source_base = &source_path[..base_end];
        if !source_base.starts_with('/') {
            bail!("source asset path '{source_path}' must be absolute");
        }
        let directory_end = if source_base.ends_with('/') {
            source_base.len()
        } else {
            source_base.rfind('/').map(|index| index + 1).unwrap_or(0)
        };
        let mut combined = source_base[..directory_end].to_owned();
        combined.push_str(given_path);
        Self::parse(&combined)
    }

    pub fn cache_key(&self) -> String {
        let mut key = self.base_path.to_lowercase();
        if let Some(sub_path) = &self.sub_path {
            key.push(':');
            key.push_str(sub_path);
        }
        for directive in &self.directives {
            key.push('?');
            key.push_str(directive);
        }
        key
    }
}

/// Validates and normalizes a Starbound base asset path.
///
/// Base paths are absolute, slash-separated, and may not contain empty,
/// current-directory, or parent-directory components. The original case is
/// preserved while lookup keys are case-insensitive. Parse full references
/// with [`AssetReference::parse`] instead.
pub fn normalize_asset_path(path: &str) -> Result<String> {
    if !path.starts_with('/') {
        bail!("asset path '{path}' must be absolute");
    }
    if path.len() == 1 || path.ends_with('/') {
        bail!("asset path '{path}' must name a file");
    }

    let mut normalized = String::with_capacity(path.len());
    normalized.push('/');
    for (index, component) in path[1..].split('/').enumerate() {
        if component.is_empty() {
            bail!("asset path '{path}' contains consecutive slashes");
        }
        if component == "." || component == ".." {
            bail!("asset path '{path}' contains a forbidden path component");
        }
        if component.contains(':') || component.contains('?') {
            bail!("asset base path '{path}' contains a sub-path or directive marker");
        }
        if index != 0 {
            normalized.push('/');
        }
        normalized.push_str(component);
    }
    Ok(normalized)
}

pub fn lookup_key(path: &str) -> Result<String> {
    Ok(normalize_asset_path(path)?.to_lowercase())
}

pub fn asset_path_from_relative(path: &Path) -> Result<String> {
    let mut output = String::from("/");
    let mut first = true;
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                let value = value
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("asset filesystem path is not valid UTF-8: {}", path.display()))?;
                if !first {
                    output.push('/');
                }
                first = false;
                output.push_str(value);
            }
            _ => bail!("asset filesystem path contains a non-relative component: {}", path.display()),
        }
    }
    normalize_asset_path(&output)
}

pub fn safe_output_path(root: &Path, asset_path: &str) -> Result<PathBuf> {
    let normalized = normalize_asset_path(asset_path)?;
    let mut output = root.to_path_buf();
    for component in normalized[1..].split('/') {
        output.push(component);
    }
    Ok(output)
}

pub fn extension(path: &str) -> &str {
    let base_end = path.find(|character| character == ':' || character == '?').unwrap_or(path.len());
    let file = path[..base_end].rsplit('/').next().unwrap_or(&path[..base_end]);
    file.rsplit_once('.').map(|(_, extension)| extension).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_safe_paths() {
        assert_eq!(normalize_asset_path("/objects/test.config").unwrap(), "/objects/test.config");
        assert!(normalize_asset_path("objects/test.config").is_err());
        assert!(normalize_asset_path("/objects/../test.config").is_err());
        assert!(normalize_asset_path("/objects//test.config").is_err());
    }

    #[test]
    fn parses_starbound_asset_references() {
        let reference = AssetReference::parse("/items/test.config:root.array[2]?replace;ff00ff?crop;0;0;8;8").unwrap();
        assert_eq!(reference.base_path, "/items/test.config");
        assert_eq!(reference.sub_path.as_deref(), Some("root.array[2]"));
        assert_eq!(reference.directives, ["replace;ff00ff", "crop;0;0;8;8"]);
        assert_eq!(reference.join(), "/items/test.config:root.array[2]?replace;ff00ff?crop;0;0;8;8");
    }

    #[test]
    fn resolves_relative_references_from_source_directory() {
        let reference = AssetReference::relative_to("/plants/trees/oak/oak.modularstem", "oak.png:frames[0]").unwrap();
        assert_eq!(reference.join(), "/plants/trees/oak/oak.png:frames[0]");

        let from_directory = AssetReference::relative_to("/plants/trees/oak/", "oak.png").unwrap();
        assert_eq!(from_directory.join(), "/plants/trees/oak/oak.png");
    }

    #[test]
    fn empty_directives_are_ignored_like_vanilla() {
        let reference = AssetReference::parse("/image.png???flipx??").unwrap();
        assert_eq!(reference.directives, ["flipx"]);
        assert_eq!(reference.join(), "/image.png?flipx");
    }
}
