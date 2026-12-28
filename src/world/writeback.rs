//! Bounded, coalescing persistence shared by World sectors and gameplay stores.
//! An accepted write is immediately readable. Dirty records survive I/O errors;
//! only the exact revision written by the worker becomes clean.
use super::packed;
use anyhow::{bail, Context, Result};
use std::{collections::BTreeMap, fs, io::Write, path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex}, thread::{self, JoinHandle}, time::{Duration, Instant}};

/// How hard a checkpoint pushes records to stable storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// fsync each record and its directory (strongest, most SSD flushes).
    Full,
    /// fsync each record, each touched directory once per checkpoint.
    #[default]
    Batch,
    /// No fsync: the OS writes its cache back; a power cut can fall back to
    /// the `.bak` copy of the previous record.
    Os,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all="camelCase")]
pub struct WriteBackStats {
    pub bytes: usize,
    pub records: usize,
    pub dirty_records: usize,
    pub disk_writes: u64,
    pub coalesced_writes: u64,
    pub pressure_flushes: u64,
    pub failures: u64,
    /// Writes skipped because the bytes equal the last durable version.
    pub unchanged_skips: u64,
}
/// How the bytes of an entry become a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// As they are.
    Plain,
    /// A `packed` record.
    Record,
    /// World JSON (`packed::publish_json`).
    Json,
}
/// `packed`: the bytes are in their file form. Until then they are what the
/// World handed over; the storage thread compresses them, not the World.
struct Entry { bytes: Arc<[u8]>, print: (usize, u64), kind: Kind, packed: bool, revision: u64, access: u64, dirty: bool, priority: u8 }
impl Entry {
    fn charge(&self, path: &Path) -> usize { self.bytes.len() + path.as_os_str().len() + 128 }
}
#[derive(Default)]
struct State {
    entries: BTreeMap<PathBuf, Entry>, clock: u64, stats: WriteBackStats,
    stopping: bool, last_error: Option<String>,
    /// (length, hash) of the last bytes written to (or read from) disk per
    /// path: identical rewrites never reach the disk.
    durable: std::collections::HashMap<PathBuf, (usize, u64)>,
    /// Entries still to be compressed, and their size.
    raw: std::collections::BTreeSet<PathBuf>, raw_bytes: usize,
}
impl State {
    fn insert(&mut self, path: PathBuf, entry: Entry) {
        self.remove(&path);
        self.stats.bytes += entry.charge(&path);
        if !entry.packed { self.raw_bytes += entry.bytes.len(); self.raw.insert(path.clone()); }
        self.entries.insert(path, entry);
    }
    fn remove(&mut self, path: &Path) -> Option<Entry> {
        let old = self.entries.remove(path)?;
        self.stats.bytes -= old.charge(path);
        if self.raw.remove(path) { self.raw_bytes -= old.bytes.len(); }
        Some(old)
    }
    /// Replace the bytes of an unchanged entry with their file form.
    fn set_packed(&mut self, path: &Path, revision: u64, bytes: Arc<[u8]>) {
        if !self.entries.get(path).is_some_and(|entry| entry.revision == revision && !entry.packed) { return; }
        if let Some(mut entry) = self.remove(path) { entry.bytes = bytes; entry.packed = true; self.insert(path.to_owned(), entry); }
    }
}
/// The file form of `bytes`.
fn pack(kind: Kind, bytes: &Arc<[u8]>) -> Arc<[u8]> {
    match kind {
        Kind::Plain => None,
        Kind::Record => packed::pack(bytes, packed::level()),
        Kind::Json => packed::pack_json(bytes, packed::level()),
    }.map_or_else(|| bytes.clone(), Arc::from)
}
fn fingerprint(bytes: &[u8]) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    (bytes.len(), hasher.finish())
}
struct Inner {
    state: Mutex<State>, io: Mutex<()>, wake: Condvar,
    capacity: usize, retain_clean: bool, interval: Duration,
    durability: Mutex<Durability>,
}
impl Inner {
    /// This much uncompressed data wakes the storage thread before its
    /// checkpoint, so the buffer holds many more changes.
    fn raw_limit(&self) -> usize { (self.capacity / 2).min(8 << 20) }
    /// Compress what waits for it; how many bytes the buffer gained.
    fn pack_waiting(&self) -> Result<usize> {
        let lock = || self.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"));
        let waiting = {
            let state = lock()?;
            state.raw.iter().filter_map(|path| state.entries.get(path).map(|e| (path.clone(), e.revision, e.kind, e.bytes.clone()))).collect::<Vec<_>>()
        };
        let mut gained = 0;
        for (path, revision, kind, bytes) in waiting {
            let packed = pack(kind, &bytes);
            gained += bytes.len().saturating_sub(packed.len());
            lock()?.set_packed(&path, revision, packed);
        }
        Ok(gained)
    }
}
pub struct WriteBackStore { inner: Arc<Inner>, worker: Mutex<Option<JoinHandle<()>>> }
impl WriteBackStore {
    pub fn new(capacity: usize, retain_clean: bool, interval: Duration) -> Result<Arc<Self>> {
        if capacity == 0 || interval.is_zero() { bail!("writeback capacity and interval must be positive"); }
        let inner = Arc::new(Inner { state: Mutex::new(State::default()), io: Mutex::new(()),
            wake: Condvar::new(), capacity, retain_clean, interval, durability: Mutex::new(Durability::default()) });
        let worker_inner = inner.clone();
        let worker = thread::Builder::new().name("flux-storage".into()).spawn(move || {
            let mut deadline = Instant::now() + worker_inner.interval;
            loop {
                let Ok(mut state) = worker_inner.state.lock() else { break; };
                while !state.stopping && Instant::now() < deadline && state.raw_bytes <= worker_inner.raw_limit() {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let Ok((next, _)) = worker_inner.wake.wait_timeout(state, remaining) else { return; };
                    state = next;
                }
                if state.stopping { break; }
                drop(state);
                if Instant::now() < deadline {
                    if worker_inner.pack_waiting().is_err() { break; }
                    continue;
                }
                if let Err(error) = flush_inner(&worker_inner) {
                    tracing::error!(error = %format!("{error:#}"), "storage checkpoint failed; dirty records retained");
                }
                deadline = Instant::now() + worker_inner.interval;
            }
        }).context("spawn storage checkpoint worker")?;
        Ok(Arc::new(Self { inner, worker: Mutex::new(Some(worker)) }))
    }
    pub fn set_durability(&self, durability: Durability) {
        if let Ok(mut d) = self.inner.durability.lock() { *d = durability; }
    }
    pub fn durability(&self) -> Durability { self.inner.durability.lock().map(|d| *d).unwrap_or_default() }
    pub fn write(&self, path: &Path, bytes: Vec<u8>) -> Result<()> { self.write_with_priority(path, bytes, 1) }
    /// Lower priorities checkpoint first. Inventory receipts must reach disk
    /// before a later checkpoint retires their picked-up ItemDrop.
    pub fn write_with_priority(&self, path: &Path, bytes: Vec<u8>, priority: u8) -> Result<()> { self.stage(path, bytes, priority, Kind::Plain) }
    /// A plain `packed` record; it is compressed on the storage thread.
    pub fn write_record(&self, path: &Path, record: Vec<u8>) -> Result<()> { self.stage(path, record, 1, Kind::Record) }
    /// World JSON; it is compressed on the storage thread.
    pub fn write_json(&self, path: &Path, text: Vec<u8>) -> Result<()> { self.stage(path, text, 1, Kind::Json) }
    fn stage(&self, path: &Path, bytes: Vec<u8>, priority: u8, kind: Kind) -> Result<()> {
        let mut bytes: Arc<[u8]> = bytes.into();
        let print = fingerprint(&bytes);
        let mut packed = kind == Kind::Plain || packed::level().is_none();
        let extra = path.as_os_str().len() + 128;
        if bytes.len() + extra > self.inner.capacity && !packed { bytes = pack(kind, &bytes); packed = true; }
        let charge = bytes.len() + extra;
        if charge > self.inner.capacity {
            // Oversized records do not bypass the RAM limit or older pending
            // revisions. Exceptional synchronous I/O provides backpressure.
            let _io = self.inner.io.lock().map_err(|_| anyhow::anyhow!("storage I/O lock poisoned"))?;
            let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
            if state.durable.get(path) == Some(&print) && !state.entries.get(path).is_some_and(|e| e.dirty) {
                state.stats.unchanged_skips += 1;
                return Ok(());
            }
            let durability = self.durability();
            write_file(path, kind, &bytes, durability)?;
            if durability != Durability::Os { if let Some(parent) = path.parent() { sync_directory(parent)?; } }
            state.remove(path);
            state.durable.insert(path.to_owned(), print);
            state.stats.disk_writes += 1;
            return Ok(());
        }
        loop {
            let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
            if state.entries.get(path).is_some_and(|old| old.print == print) { return Ok(()); }
            // Not pending and identical to the durable version: nothing to do.
            if !state.entries.get(path).is_some_and(|e| e.dirty) && state.durable.get(path) == Some(&print) {
                state.stats.unchanged_skips += 1;
                return Ok(());
            }
            let previous_charge = state.entries.get(path).map_or(0, |old| old.charge(path));
            while state.stats.bytes - previous_charge + charge > self.inner.capacity {
                let candidate = state.entries.iter().filter(|(key, entry)| key.as_path() != path && !entry.dirty)
                    .min_by_key(|(_, entry)| entry.access).map(|(key, _)| key.clone());
                let Some(key) = candidate else { break; };
                state.remove(&key);
            }
            if state.stats.bytes - previous_charge + charge <= self.inner.capacity {
                state.clock = state.clock.checked_add(1).context("storage revision exhausted")?;
                let revision = state.clock;
                if state.entries.get(path).is_some_and(|old| old.dirty) { state.stats.coalesced_writes += 1; }
                state.insert(path.to_owned(), Entry { bytes, print, kind, packed, revision, access: revision, dirty: true, priority });
                if state.raw_bytes > self.inner.raw_limit() { self.inner.wake.notify_one(); }
                return Ok(());
            }
            state.stats.pressure_flushes += 1;
            drop(state);
            if self.inner.pack_waiting()? == 0 { self.flush()?; }
        }
    }
    pub fn contains(&self, path: &Path) -> bool {
        self.inner.state.lock().map(|state| state.entries.contains_key(path)).unwrap_or(false)
    }
    pub fn cached(&self, path: &Path) -> Result<Option<Arc<[u8]>>> {
        let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        state.clock = state.clock.checked_add(1).context("storage revision exhausted")?;
        let access = state.clock;
        Ok(state.entries.get_mut(path).map(|entry| { entry.access = access; entry.bytes.clone() }))
    }
    pub fn cached_paths(&self) -> Result<Vec<PathBuf>> {
        Ok(self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?.entries.keys().cloned().collect())
    }
    /// Drop every cached record (dirty or clean) under `prefix`: the files
    /// are being deleted (expired temporary World), so nothing may be
    /// written back afterwards. Holds the I/O lock against a flush in flight.
    pub fn discard_prefix(&self, prefix: &Path) -> Result<usize> {
        let _io = self.inner.io.lock().map_err(|_| anyhow::anyhow!("storage io lock poisoned"))?;
        let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        let doomed: Vec<PathBuf> = state.entries.keys().filter(|p| p.starts_with(prefix)).cloned().collect();
        for path in &doomed {
            if let Some(old) = state.remove(path) {
                if old.dirty { state.stats.dirty_records = state.stats.dirty_records.saturating_sub(1); }
            }
            state.durable.remove(path);
        }
        Ok(doomed.len())
    }

    pub fn discard_clean(&self, path: &Path) -> Result<bool> {
        let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        if state.entries.get(path).is_some_and(|entry| entry.dirty) { return Ok(false); }
        state.remove(path);
        Ok(true)
    }
    /// A stored file. A `packed` record comes back in either form.
    pub fn read(&self, path: &Path) -> Result<Arc<[u8]>> { self.load(path, Kind::Plain) }
    /// The text of a World JSON file, whatever its form.
    pub fn read_json(&self, path: &Path) -> Result<Arc<[u8]>> { self.load(path, Kind::Json) }
    fn load(&self, path: &Path, kind: Kind) -> Result<Arc<[u8]>> {
        let text = |bytes: Arc<[u8]>| if kind == Kind::Json && packed::is_packed_json(&bytes) {
            packed::json_text(&bytes).map(|text| Arc::from(text.into_owned()))
        } else { Ok(bytes) };
        if let Some(bytes) = self.cached(path)? { return text(bytes); }
        // Serialize disk reads against backup rotation. Recheck pending writes
        // before inserting a clean disk record, so newer RAM state always wins.
        let _io = self.inner.io.lock().map_err(|_| anyhow::anyhow!("storage I/O lock poisoned"))?;
        if let Some(bytes) = self.cached(path)? { return text(bytes); }
        let stored: Arc<[u8]> = if kind == Kind::Json { packed::read_json(path)? }
            else { fs::read(path).with_context(|| format!("read {}", path.display()))? }.into();
        // What a World would write again is the plain form.
        let plain: Arc<[u8]> = match packed::unpack(&stored, packed::MAX_UNPACKED) {
            Ok(std::borrow::Cow::Owned(plain)) => plain.into(),
            _ => stored.clone(),
        };
        let print = fingerprint(&plain);
        let mut state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        state.durable.insert(path.to_owned(), print);
        if !self.inner.retain_clean { return Ok(plain); }
        if let Some(entry) = state.entries.get(path) { return text(entry.bytes.clone()); }
        let charge = stored.len() + path.as_os_str().len() + 128;
        while charge <= self.inner.capacity && state.stats.bytes + charge > self.inner.capacity {
            let candidate = state.entries.iter().filter(|(_, entry)| !entry.dirty)
                .min_by_key(|(_, entry)| entry.access).map(|(key, _)| key.clone());
            let Some(key) = candidate else { break; };
            state.remove(&key);
        }
        if state.stats.bytes + charge <= self.inner.capacity {
            state.clock = state.clock.checked_add(1).context("storage revision exhausted")?;
            let revision = state.clock;
            state.insert(path.to_owned(), Entry { bytes: stored, print, kind, packed: kind != Kind::Json || packed::level().is_none(),
                revision, access: revision, dirty: false, priority: 1 });
        }
        Ok(plain)
    }
    /// Compress every stored file below `roots` that is not yet (`packed::compact`).
    pub fn compact(&self, roots: &[PathBuf]) -> Result<packed::CompactReport> { packed::compact(roots, &self.inner.io) }
    pub fn flush(&self) -> Result<usize> { flush_inner(&self.inner) }
    pub fn stats(&self) -> Result<WriteBackStats> {
        let state = self.inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        Ok(WriteBackStats { records: state.entries.len(),
            dirty_records: state.entries.values().filter(|entry| entry.dirty).count(), ..state.stats })
    }
    pub fn last_error(&self) -> Option<String> { self.inner.state.lock().ok()?.last_error.clone() }
}
/// The text of the World JSON file `path` from `store` or the disk; `None`
/// when there is none.
pub fn load_json(store: Option<&WriteBackStore>, path: &Path) -> Result<Option<Arc<[u8]>>> {
    if !store.is_some_and(|store| store.contains(path)) && !packed::json_exists(path) { return Ok(None); }
    match store { Some(store) => store.read_json(path), None => packed::read_json(path).map(Arc::from) }.map(Some)
}
/// Store World JSON through `store`, or at once without one.
pub fn save_json(store: Option<&WriteBackStore>, path: &Path, text: Vec<u8>) -> Result<()> {
    match store { Some(store) => store.write_json(path, text), None => packed::write_json(path, &text, Durability::Full) }
}
/// A registry file (Objects, Containers) that changes inside World ticks:
/// a change only marks it, and the World's storage checkpoint serializes it.
/// A big registry waits long enough between two saves that saving stays a
/// small part of the World's time.
#[derive(Default)]
pub struct StagedRegistry { unsaved: std::sync::atomic::AtomicBool, last: Mutex<Option<(std::time::Instant, std::time::Duration)>> }
impl StagedRegistry {
    const COST_SHARE: u32 = 50;
    pub fn mark(&self) { self.unsaved.store(true, std::sync::atomic::Ordering::Release); }
    /// Save if something changed and the last save is long enough ago.
    pub fn stage(&self, save: impl FnOnce() -> Result<()>) -> Result<()> {
        if !self.unsaved.load(std::sync::atomic::Ordering::Acquire) { return Ok(()); }
        if self.last.lock().ok().and_then(|last| *last).is_some_and(|(at, cost)| at.elapsed() < cost * Self::COST_SHARE) { return Ok(()); }
        self.save(save)
    }
    /// Save now, whether or not anything was marked.
    pub fn save(&self, save: impl FnOnce() -> Result<()>) -> Result<()> {
        // Cleared first: a change made during the save marks it again.
        self.unsaved.store(false, std::sync::atomic::Ordering::Release);
        let started = std::time::Instant::now();
        let result = save();
        if result.is_err() { self.mark(); }
        if let Ok(mut last) = self.last.lock() { *last = Some((std::time::Instant::now(), started.elapsed())); }
        result
    }
}
fn flush_inner(inner: &Inner) -> Result<usize> {
    let _io = inner.io.lock().map_err(|_| anyhow::anyhow!("storage I/O lock poisoned"))?;
    let records = {
        let state = inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        let mut entries = state.entries.iter().filter(|(_, entry)| entry.dirty)
            .map(|(path, entry)| (entry.priority, path.clone(), entry.revision, entry.bytes.clone(), entry.print, entry.kind, entry.packed)).collect::<Vec<_>>();
        entries.sort_by(|a,b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        entries
    };
    let durability = inner.durability.lock().map(|d| *d).unwrap_or_default();
    let mut written = 0;
    let mut directories = std::collections::BTreeSet::new();
    for (_, path, revision, mut bytes, print, kind, packed) in records {
        let unchanged = inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?
            .durable.get(&path) == Some(&print);
        if !packed && (!unchanged || inner.retain_clean) { bytes = pack(kind, &bytes); }
        if !unchanged {
            if let Err(error) = write_file(&path, kind, &bytes, durability) {
                let mut state = inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
                state.stats.failures += 1;
                state.last_error = Some(format!("{error:#}"));
                return Err(error);
            }
            match durability {
                Durability::Full => if let Some(parent) = path.parent() { sync_directory(parent)?; },
                Durability::Batch => if let Some(parent) = path.parent() { directories.insert(parent.to_path_buf()); },
                Durability::Os => {}
            }
        }
        let mut state = inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?;
        if unchanged { state.stats.unchanged_skips += 1; } else { state.stats.disk_writes += 1; }
        state.durable.insert(path.clone(), print);
        if state.entries.get(&path).is_some_and(|entry| entry.revision == revision) {
            if inner.retain_clean {
                state.set_packed(&path, revision, bytes);
                if let Some(entry) = state.entries.get_mut(&path) { entry.dirty = false; }
            } else { state.remove(&path); }
        }
        if !unchanged { written += 1; }
    }
    // Batch: one directory fsync per touched directory per checkpoint.
    for directory in directories { sync_directory(&directory)?; }
    inner.state.lock().map_err(|_| anyhow::anyhow!("storage lock poisoned"))?.last_error = None;
    Ok(written)
}
/// Full-durability atomic write (record + directory fsync), kept for
/// callers outside the write-back store.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with(path, bytes, Durability::Full)?;
    if let Some(parent) = path.parent() { sync_directory(parent)?; }
    Ok(())
}

/// Temp file (+ fsync unless Os) + `.bak` rotation + rename. The directory
/// fsync is the caller's (per record for Full, per checkpoint for Batch).
pub(crate) fn atomic_write_with(path: &Path, bytes: &[u8], durability: Durability) -> Result<()> {
    publish(path, None, path, bytes, durability)
}
fn write_file(path: &Path, kind: Kind, bytes: &[u8], durability: Durability) -> Result<()> {
    if kind == Kind::Json { packed::publish_json(path, bytes, durability) } else { atomic_write_with(path, bytes, durability) }
}
/// Publish `target`, which may replace a file of another name (`other`).
/// `preferred` is the one of them that is read while both exist. Afterwards
/// only `target` and the backup of the file it replaced are left.
pub(crate) fn publish(target: &Path, other: Option<&Path>, preferred: &Path, bytes: &[u8], durability: Durability) -> Result<()> {
    if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
    let beside = |path: &Path, suffix: &str| {
        let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("record");
        path.with_extension(format!("{extension}.{suffix}"))
    };
    let remove = |path: &Path| match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    let temporary = beside(target, "tmp");
    let mut file = fs::OpenOptions::new().create(true).truncate(true).write(true).open(&temporary)?;
    file.write_all(bytes)?;
    if durability != Durability::Os { file.sync_all()?; }
    drop(file);
    // The previous record stays as `.bak` (recovery of a corrupt file);
    // unchanged records never get here.
    let previous = [Some(preferred), Some(target), other].into_iter().flatten().find(|path| path.exists());
    if let Some(previous) = previous {
        remove(&beside(previous, "bak"))?;
        fs::rename(previous, beside(previous, "bak"))?;
    }
    if let Err(error) = fs::rename(&temporary, target) {
        if let Some(previous) = previous {
            if !previous.exists() { let _ = fs::rename(beside(previous, "bak"), previous); }
        }
        return Err(error).with_context(|| format!("commit {}", target.display()));
    }
    if let (Some(other), Some(previous)) = (other, previous) {
        remove(other)?;
        remove(&beside(if previous == target { other } else { target }, "bak"))?;
    }
    Ok(())
}

fn sync_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

impl Drop for WriteBackStore {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock() { state.stopping = true; self.inner.wake.notify_all(); }
        if let Ok(mut worker) = self.worker.lock() { if let Some(worker) = worker.take() { let _ = worker.join(); } }
        if let Err(error) = self.flush() { tracing::error!(%error, "final storage checkpoint failed"); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("flux-writeback-{name}-{}-{}", crate::runtime::process_id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
    }
    #[test]
    fn ram_storage_caches_reads_and_skips_unchanged_writes() {
        let dir = root("ram");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sector.record");
        fs::write(&path, b"disk").unwrap();
        // RamStorage: retain clean records.
        let store = WriteBackStore::new(1 << 20, true, Duration::from_secs(3600)).unwrap();
        assert_eq!(&*store.read(&path).unwrap(), b"disk");
        fs::remove_file(&path).unwrap();
        // Served from RAM after the first read (file gone on disk).
        assert_eq!(&*store.read(&path).unwrap(), b"disk");
        // Same bytes: no dirty record, no disk write.
        store.write(&path, b"disk".to_vec()).unwrap();
        assert_eq!(store.stats().unwrap().dirty_records, 0);
        store.write(&path, b"new".to_vec()).unwrap();
        store.write(&path, b"disk".to_vec()).unwrap();
        // Back to the durable bytes: the checkpoint skips the write.
        assert_eq!(store.flush().unwrap(), 0);
        assert!(!path.exists());
        store.write(&path, b"v2".to_vec()).unwrap();
        assert_eq!(store.flush().unwrap(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"v2");
        store.write(&path, b"v3".to_vec()).unwrap();
        store.flush().unwrap();
        assert_eq!(fs::read(path.with_extension("record.bak")).unwrap(), b"v2");
        // Os durability (no fsync) still rotates the previous record.
        store.set_durability(Durability::Os);
        store.write(&path, b"v4".to_vec()).unwrap();
        store.flush().unwrap();
        assert_eq!(fs::read(path.with_extension("record.bak")).unwrap(), b"v3");
        assert!(store.stats().unwrap().unchanged_skips >= 1);
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn inventory_receipt_priority_precedes_retiring_drop_records() {
        let directory=root("receipt-order");fs::create_dir_all(&directory).unwrap();
        let blocked=directory.join("a-blocked");fs::write(&blocked,b"file").unwrap();
        let receipt=directory.join("z.inventory.json");
        let store=WriteBackStore::new(4096,false,Duration::from_secs(3600)).unwrap();
        store.write(&blocked.join("drop.json"),b"retired".to_vec()).unwrap();
        store.write_with_priority(&receipt,b"receipt".to_vec(),0).unwrap();
        assert!(store.flush().is_err()); assert_eq!(fs::read(&receipt).unwrap(),b"receipt");
        fs::remove_file(blocked).unwrap();store.flush().unwrap();drop(store);fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn coalescing_read_your_writes_and_restart() {
        let root = root("coalesce"); let path = root.join("state.bin");
        let store = WriteBackStore::new(4096, true, Duration::from_secs(3600)).unwrap();
        store.write(&path, vec![1; 100]).unwrap(); store.write(&path, vec![2; 100]).unwrap();
        assert!(!path.exists()); assert_eq!(store.read(&path).unwrap().as_ref(), &[2; 100]);
        assert_eq!(store.flush().unwrap(), 1); assert_eq!(store.stats().unwrap().coalesced_writes, 1);
        assert_eq!(store.flush().unwrap(), 0); drop(store);
        assert_eq!(fs::read(&path).unwrap(), vec![2; 100]); fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn json_and_records_are_compressed_by_the_store_only() {
        packed::set_level(Some(6));
        let magic = b"FLXW2S\0\x01";
        for retain in [false, true] {
            let root = root(if retain { "packed-ram" } else { "packed" });
            let (json, sector) = (root.join("Objects.json"), root.join("0_0.w2s"));
            let text = |n: u8| format!("[\"{}\"]", (n as char).to_string().repeat(20_000)).into_bytes();
            let record = |n: u8| packed::seal(magic, &[n; 32_000]);
            // 60 kB of changes fit a 20 kB buffer once they are compressed.
            let store = WriteBackStore::new(20_000, retain, Duration::from_secs(3600)).unwrap();
            for n in [b'a', b'b'] {
                store.write_json(&json, text(n)).unwrap();
                store.write_record(&sector, record(n)).unwrap();
                assert_eq!(&*store.read_json(&json).unwrap(), &text(n)[..]);
                assert_eq!(&*packed::open(&store.read(&sector).unwrap(), magic, 32_000).unwrap(), &[n; 32_000]);
                assert_eq!(store.flush().unwrap(), 2);
                assert_eq!(store.stats().unwrap().records, if retain { 2 } else { 0 });
            }
            assert!(!json.exists() && fs::metadata(packed::packed_path(&json)).unwrap().len() < 1000);
            assert!(fs::metadata(&sector).unwrap().len() < 1000 && root.join("0_0.w2s.bak").exists());
            // The same content is no new write, also after a restart.
            store.write_json(&json, text(b'b')).unwrap();
            assert_eq!(store.flush().unwrap(), 0);
            drop(store);
            let store = WriteBackStore::new(1 << 20, retain, Duration::from_secs(3600)).unwrap();
            assert_eq!(load_json(Some(&store), &json).unwrap().as_deref(), Some(&text(b'b')[..]));
            store.read(&sector).unwrap();
            store.write_json(&json, text(b'b')).unwrap();
            store.write_record(&sector, record(b'b')).unwrap();
            assert_eq!(store.flush().unwrap(), 0);
            assert!(load_json(Some(&store), &root.join("Plants.json")).unwrap().is_none());
            drop(store);
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn the_storage_thread_compresses_before_the_checkpoint_when_much_waits() {
        packed::set_level(Some(6));
        let root = root("early");
        let store = WriteBackStore::new(400_000, false, Duration::from_secs(3600)).unwrap();
        for n in 0..8u8 { store.write_record(&root.join(format!("{n}.w2s")), packed::seal(b"FLXW2S\0\x01", &[n; 32_000])).unwrap(); }
        let started = Instant::now();
        while store.stats().unwrap().bytes > 100_000 && started.elapsed() < Duration::from_secs(20) { thread::sleep(Duration::from_millis(5)); }
        assert!(store.stats().unwrap().bytes < 100_000);
        assert_eq!(store.stats().unwrap().dirty_records, 8);
        assert_eq!(store.flush().unwrap(), 8);
        drop(store); fs::remove_dir_all(root).unwrap();
    }
    const SECTOR: &[u8; 8] = b"FLXW2S\0\x01";
    /// Runs only as the child of `a_killed_server_leaves_readable_files`.
    #[test] #[ignore]
    fn killed_writer_child() {
        let Some(root) = std::env::var_os("FLUX_TEST_KILLED_WRITER").map(PathBuf::from) else { return; };
        packed::set_level(Some(6));
        let store = WriteBackStore::new(1 << 20, false, Duration::from_secs(3600)).unwrap();
        store.set_durability(Durability::Os);
        for n in 1u64.. {
            // The JSON changes between its plain and its compressed form.
            let text = format!("{{\"n\":{n},\"pad\":\"{}\"}}", "x".repeat(if n % 3 == 0 { 10 } else { 50_000 }));
            store.write_json(&root.join("Objects.json"), text.into_bytes()).unwrap();
            store.write_record(&root.join("0_0.w2s"), packed::seal(SECTOR, &n.to_be_bytes().repeat(4000))).unwrap();
            store.flush().unwrap();
            fs::write(root.join("saved"), n.to_string()).unwrap();
        }
    }
    #[test]
    fn a_killed_server_leaves_readable_files() {
        let root = root("killed"); fs::create_dir_all(&root).unwrap();
        for round in 0..25u64 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "world::writeback::tests::killed_writer_child"])
                .env("FLUX_TEST_KILLED_WRITER", &root).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .spawn().unwrap();
            let _ = fs::remove_file(root.join("saved"));
            let started = Instant::now();
            while !root.join("saved").exists() && started.elapsed() < Duration::from_secs(20) { thread::sleep(Duration::from_millis(1)); }
            thread::sleep(Duration::from_micros(round * 1370));
            child.kill().unwrap(); child.wait().unwrap();
            let saved: u64 = fs::read_to_string(root.join("saved")).unwrap().parse().unwrap_or(1);
            let json: serde_json::Value = serde_json::from_slice(&load_json(None, &root.join("Objects.json")).unwrap().unwrap()).unwrap();
            // At most the save that was interrupted is lost.
            assert!(json["n"].as_u64().unwrap() >= saved, "round {round}: {} < {saved}", json["n"]);
            let sector = root.join("0_0.w2s");
            let bytes = [sector.clone(), root.join("0_0.w2s.bak")].iter().find_map(|path| fs::read(path).ok()).unwrap();
            let data = packed::open(&bytes, SECTOR, 32_000).unwrap();
            assert!(u64::from_be_bytes(data[..8].try_into().unwrap()) >= saved);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn pressure_is_bounded_and_durable() {
        let root = root("pressure");
        let store = WriteBackStore::new(600, true, Duration::from_secs(3600)).unwrap();
        for index in 0..20 { store.write(&root.join(format!("{index}.bin")), vec![index; 200]).unwrap();
            assert!(store.stats().unwrap().bytes <= 600); }
        store.flush().unwrap(); assert!(store.stats().unwrap().pressure_flushes > 0);
        for index in 0..20 { assert_eq!(fs::read(root.join(format!("{index}.bin"))).unwrap(), vec![index; 200]); }
        drop(store); fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn io_error_keeps_latest_dirty_record_for_retry() {
        let root = root("failure"); fs::create_dir_all(&root).unwrap();
        let blocked = root.join("blocked"); fs::write(&blocked, b"file").unwrap();
        let path = blocked.join("record");
        let store = WriteBackStore::new(4096, false, Duration::from_secs(3600)).unwrap();
        store.write(&path, vec![7; 10]).unwrap(); assert!(store.flush().is_err());
        assert_eq!(store.stats().unwrap().dirty_records, 1); assert!(store.last_error().is_some());
        fs::remove_file(blocked).unwrap(); store.flush().unwrap();
        assert_eq!(fs::read(path).unwrap(), vec![7; 10]); drop(store); fs::remove_dir_all(root).unwrap();
    }
}
