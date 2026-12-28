//! Iteration order of Vanilla `StringMap` (`Star::FlatHashMap<String, T>`).
//!
//! Several Vanilla algorithms iterate a `StringMap` and feed the visit order
//! into a seeded choice (e.g. `DungeonGenerator::findConnectablePart`), so
//! the order is observable behaviour. This reproduces it exactly:
//! `hash<String>` (PLHasher) + `FlatHashTable` robin-hood insertion and
//! growth, for 64-bit `size_t` builds.

use std::collections::HashMap;

const FILLED_HASH_BIT: u64 = 1 << 63;
const MIN_CAPACITY: usize = 8;
const MAX_FILL_LEVEL: f64 = 0.7;

/// Vanilla: `hash<String>::operator()` — PLHasher over the UTF-8 bytes.
/// `char` is signed on every Vanilla target, so bytes >= 0x80 sign-extend.
pub fn star_string_hash(text: &str) -> u64 {
    text.bytes().fold(0u64, |hash, byte| hash.wrapping_mul(101).wrapping_add(byte as i8 as i64 as u64))
}

/// A string-keyed map that iterates in Vanilla `StringMap` order. Hashing
/// uses the key as written (Vanilla is case-sensitive); lookup is by the
/// ASCII-lowercased key.
#[derive(Debug, Clone)]
pub struct StarStringMap<V> {
    entries: Vec<V>,
    index: HashMap<String, usize>,
    /// `FlatHashTable::m_buckets` without the end marker: (hash, entry).
    buckets: Vec<Option<(u64, usize)>>,
    filled: usize,
}

impl<V> Default for StarStringMap<V> {
    fn default() -> Self {
        Self { entries: Vec::new(), index: HashMap::new(), buckets: Vec::new(), filled: 0 }
    }
}

impl<V> StarStringMap<V> {
    pub fn new() -> Self { Self::default() }

    pub fn len(&self) -> usize { self.entries.len() }

    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    /// Returns false (and keeps the old value) when the key already exists.
    pub fn insert(&mut self, key: &str, value: V) -> bool {
        let lookup = key.to_ascii_lowercase();
        if self.index.contains_key(&lookup) { return false; }
        let entry = self.entries.len();
        self.entries.push(value);
        self.index.insert(lookup, entry);
        // Vanilla: FlatHashTable::insert.
        if self.buckets.is_empty() || (self.filled + 1) as f64 > self.buckets.len() as f64 * MAX_FILL_LEVEL {
            self.check_capacity(1);
        }
        self.place(star_string_hash(key) | FILLED_HASH_BIT, entry);
        true
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        let entry = match self.index.get(key) {
            Some(entry) => *entry,
            None => *self.index.get(&key.to_ascii_lowercase())?,
        };
        self.entries.get(entry)
    }

    /// Values in Vanilla iteration order (bucket order).
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.buckets.iter().flatten().map(|(_, entry)| &self.entries[*entry])
    }

    /// Vanilla: FlatHashTable::checkCapacity (rehash in old bucket order).
    fn check_capacity(&mut self, additional: usize) {
        let mut size = if self.buckets.is_empty() { MIN_CAPACITY } else { self.buckets.len() };
        while (self.filled + additional) as f64 / size as f64 > MAX_FILL_LEVEL { size *= 2; }
        if size == self.buckets.len() { return; }
        let old = std::mem::replace(&mut self.buckets, vec![None; size]);
        self.filled = 0;
        for (hash, entry) in old.into_iter().flatten() { self.place(hash, entry); }
    }

    /// Robin-hood probe of FlatHashTable::insert for a key known to be new.
    fn place(&mut self, mut hash: u64, mut entry: usize) {
        let mask = self.buckets.len() - 1;
        let mut target = hash as usize & mask;
        let mut current = target;
        loop {
            match &mut self.buckets[current] {
                Some((entry_hash, entry_index)) => {
                    let entry_target = *entry_hash as usize & mask;
                    let entry_error = current.wrapping_sub(entry_target) & mask;
                    let add_error = current.wrapping_sub(target) & mask;
                    if add_error > entry_error {
                        std::mem::swap(&mut hash, entry_hash);
                        std::mem::swap(&mut entry, entry_index);
                        target = entry_target;
                    }
                    current = (current + 1) & mask;
                }
                slot => {
                    *slot = Some((hash, entry));
                    self.filled += 1;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iterates_in_vanilla_string_map_order() {
        // 'a'=97 -> bucket 1, 'b' -> 2, 'c' -> 3; 'i'=105 -> bucket 1 and
        // displaces b and c by robin hood: a, i, b, c.
        let mut map = StarStringMap::new();
        for key in ["a", "b", "c", "i"] { assert!(map.insert(key, key)); }
        assert!(!map.insert("A", "dup"));
        assert_eq!(map.values().copied().collect::<Vec<_>>(), ["a", "i", "b", "c"]);
        // Growth past 0.7 * 8 rehashes into 16 buckets: plain hash order.
        for key in ["d", "e"] { map.insert(key, key); }
        assert_eq!(map.values().copied().collect::<Vec<_>>(), ["a", "b", "c", "d", "e", "i"]);
        assert_eq!(star_string_hash("ab"), 97 * 101 + 98);
        assert_eq!(map.get("I"), Some(&"i"));
    }
}
