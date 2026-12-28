//! Ordering helpers for Vanilla's custom `StringMap` / `FlatHashMap`.
//!
//! Starbound serializes and scans map containers by iterating its Robin-Hood
//! flat hash table in bucket order. That order is observable in `SBAsset6`
//! indexes, native DataStream JSON objects, `Assets::scan`, and database
//! first-definition-wins behaviour.

#[derive(Debug, Clone, Copy)]
struct Bucket {
    hash: usize,
    index: Option<usize>,
}

impl Default for Bucket {
    fn default() -> Self {
        Self { hash: 0, index: None }
    }
}

#[derive(Debug, Clone, Copy)]
enum StringMapKind {
    CaseSensitive,
    CaseInsensitive,
}

struct VanillaStringMapOrder<'a> {
    keys: Vec<&'a str>,
    buckets: Vec<Bucket>,
    filled: usize,
    kind: StringMapKind,
}

impl<'a> VanillaStringMapOrder<'a> {
    const MIN_CAPACITY: usize = 8;
    const FILLED_HASH_BIT: usize = 1usize << (usize::BITS - 1);

    fn new(keys: Vec<&'a str>, kind: StringMapKind) -> Self {
        Self {
            keys,
            buckets: Vec::new(),
            filled: 0,
            kind,
        }
    }

    fn bucket_count(&self) -> usize {
        self.buckets.len().saturating_sub(1)
    }

    fn hash_bucket(&self, hash: usize) -> usize {
        hash & (self.bucket_count() - 1)
    }

    fn bucket_error(&self, current: usize, target: usize) -> usize {
        self.hash_bucket(current.wrapping_sub(target))
    }

    fn key_hash(&self, index: usize) -> usize {
        match self.kind {
            StringMapKind::CaseSensitive => vanilla_string_hash(self.keys[index]),
            StringMapKind::CaseInsensitive => {
                vanilla_case_insensitive_string_hash(self.keys[index])
            }
        }
    }

    fn keys_equal(&self, left: usize, right: usize) -> bool {
        match self.kind {
            StringMapKind::CaseSensitive => self.keys[left] == self.keys[right],
            StringMapKind::CaseInsensitive => {
                self.keys[left].eq_ignore_ascii_case(self.keys[right])
            }
        }
    }

    fn ensure_capacity(&mut self, additional: usize) {
        if additional == 0 {
            return;
        }

        let mut new_size = if self.buckets.is_empty() {
            Self::MIN_CAPACITY
        } else {
            self.bucket_count()
        };
        while (self.filled + additional) * 10 > new_size * 7 {
            new_size *= 2;
        }
        if !self.buckets.is_empty() && new_size == self.bucket_count() {
            return;
        }

        let old_buckets =
            std::mem::replace(&mut self.buckets, vec![Bucket::default(); new_size + 1]);
        self.filled = 0;
        for bucket in old_buckets {
            if let Some(index) = bucket.index {
                self.insert(index);
            }
        }
    }

    fn insert(&mut self, mut index: usize) {
        if self.buckets.is_empty() || (self.filled + 1) * 10 > self.bucket_count() * 7 {
            self.ensure_capacity(1);
        }

        let mut hash = self.key_hash(index) | Self::FILLED_HASH_BIT;
        let mut target_bucket = self.hash_bucket(hash);
        let mut current_bucket = target_bucket;

        loop {
            let occupied = self.buckets[current_bucket].index;
            if let Some(existing_index) = occupied {
                if self.buckets[current_bucket].hash == hash
                    && self.keys_equal(existing_index, index)
                {
                    return;
                }

                let entry_target_bucket = self.hash_bucket(self.buckets[current_bucket].hash);
                let entry_error = self.bucket_error(current_bucket, entry_target_bucket);
                let add_error = self.bucket_error(current_bucket, target_bucket);
                if add_error > entry_error {
                    std::mem::swap(
                        &mut index,
                        self.buckets[current_bucket]
                            .index
                            .as_mut()
                            .expect("occupied bucket"),
                    );
                    std::mem::swap(&mut hash, &mut self.buckets[current_bucket].hash);
                    target_bucket = entry_target_bucket;
                }
                current_bucket = self.hash_bucket(current_bucket + 1);
            } else {
                self.buckets[current_bucket] = Bucket {
                    hash,
                    index: Some(index),
                };
                self.filled += 1;
                return;
            }
        }
    }
}

fn vanilla_map_indices<'a>(
    keys: impl IntoIterator<Item = &'a str>,
    kind: StringMapKind,
) -> Vec<usize> {
    let keys = keys.into_iter().collect::<Vec<_>>();
    if keys.is_empty() {
        return Vec::new();
    }
    let key_count = keys.len();
    let mut table = VanillaStringMapOrder::new(keys, kind);
    for index in 0..key_count {
        table.insert(index);
    }
    table
        .buckets
        .into_iter()
        .filter_map(|bucket| bucket.index)
        .collect()
}

/// Return input indexes in the bucket-iteration order used by Vanilla's
/// case-sensitive `StringMap`. Input order is map insertion order.
pub(crate) fn vanilla_string_map_indices<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Vec<usize> {
    vanilla_map_indices(keys, StringMapKind::CaseSensitive)
}

/// Return input indexes in the bucket-iteration order used by Vanilla's
/// `CaseInsensitiveStringMap`. Duplicate keys retain the first spelling/index.
pub(crate) fn vanilla_case_insensitive_string_map_indices<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Vec<usize> {
    vanilla_map_indices(keys, StringMapKind::CaseInsensitive)
}

fn vanilla_string_hash(value: &str) -> usize {
    let mut hash = 0usize;
    for byte in value.as_bytes() {
        // `Star::String::utf8()` exposes `char`. Supported Starbound
        // targets use signed char, so preserve sign extension to size_t.
        let signed = *byte as i8 as isize as usize;
        hash = hash.wrapping_mul(101).wrapping_add(signed);
    }
    hash
}

fn vanilla_case_insensitive_string_hash(value: &str) -> usize {
    let mut hash = 0usize;
    for character in value.chars() {
        // Star::String::toLower only folds ASCII A-Z and hashes UTF-32 code
        // points for CaseInsensitiveStringHash.
        let codepoint = match character {
            'A'..='Z' => character as usize + 32,
            _ => character as usize,
        };
        hash = hash.wrapping_mul(101).wrapping_add(codepoint);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn matches_bundled_flat_hash_map_reference_order() {
        let keys = [
            "/objects/a.config",
            "/items/b.item",
            "/dungeons/c.dungeon",
            "/music/z.ogg",
            "/textures/x.png",
            "/biomes/y.biome",
            "/foo/bar.json",
            "/foo/Baz.json",
            "/plants/tree.modularstem",
            "/objects/another.object",
        ];
        assert_eq!(
            vanilla_string_map_indices(keys),
            vec![3, 9, 1, 7, 4, 8, 5, 0, 2, 6]
        );
    }

    #[test]
    fn duplicate_keys_keep_first_index() {
        assert_eq!(vanilla_string_map_indices(["/a", "/b", "/a"]), vec![0, 1]);
    }

    #[test]
    fn case_insensitive_duplicates_keep_first_spelling() {
        let order = vanilla_case_insensitive_string_map_indices([
            "/Objects/Chair.object",
            "/items/tool.item",
            "/objects/chair.object",
        ]);
        assert_eq!(order.len(), 2);
        assert!(order.contains(&0));
        assert!(order.contains(&1));
        assert!(!order.contains(&2));
    }
}
