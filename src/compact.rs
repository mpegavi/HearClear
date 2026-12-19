use crate::Result;
use memmap2::Mmap;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, Weak},
    time::Duration,
};

pub(crate) const HASHES: usize = 1 << 20;
/// Frame/hash split of a candidate row: low bits are the hash, the rest the frame.
pub(crate) const HASH_BITS: u32 = 20;
/// Small compact indexes are transposed once into a shared in-memory map.
/// Larger ones (the NPC pack carries hundreds of millions of rows) are
/// transposed on demand per recording, with a tiny shared LRU cache, so they
/// never materialise a second full copy of the posting rows.
const TRANSPOSE_ROW_LIMIT: u64 = 8 << 20;

#[derive(Deserialize)]
struct Index {
    binding: Option<String>,
    signature: String,
    cap: usize,
    storage: String,
    frame_bits: u32,
    source_bytes: Option<u64>,
    source_mtime_ns: Option<u128>,
    metadata_bytes: Option<u64>,
    metadata_sha256: Option<String>,
    resource_id: Option<String>,
    audio_revision: Option<String>,
    postings_revision: Option<String>,
    #[serde(default)]
    full_postings: bool,
    source_rows: Option<u64>,
    source_sha256: Option<String>,
}

pub struct Compact {
    counts: Vec<u64>,
    offsets: Vec<u64>,
    postings: Npy,
    frame_bits: u32,
    pub(crate) metadata_sha256: Option<String>,
    pub(crate) source_rows: Option<u64>,
    pub(crate) source_sha256: Option<String>,
    /// The compact index kept every source posting row. Only such an index can
    /// transpose a recording's reference rows out of the hash-grouped forward
    /// index (upstream `compact_postings.py:180-181`).
    full_postings: bool,
    /// Shared reference index for this packed file. All worker Libraries that
    /// open the same pack share one cache, so the transpose is done once
    /// (small packs) or per recording once across workers (large packs).
    shared_reference: Arc<SharedReference>,
    /// Whether this instance may transpose a recording out of the forward
    /// index. The player thread forbids it (K03): on a large pack that is one
    /// pass over the whole posting array, and it would stall the audio path.
    /// A pack that ships a per-recording index never needs the scan at all.
    scan_allowed: bool,
    /// Reusable scratch buffer for `lookup_scoped`: the per-hash row decode
    /// would otherwise allocate a fresh `Vec<u32>` on every query hash.
    scratch: Vec<u32>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ReferenceKey {
    path: PathBuf,
    len: u64,
    data: u64,
}

/// Upstream keeps the last two transposed recordings
/// (`compact_postings.py:190-191`).
const REFERENCE_RECENT: usize = 2;

/// How long a caller waits for another thread's reference transpose before it
/// gives up and reports the rows as unavailable.
///
/// K03: the player thread must never block on the audio path. The wait used
/// to be unbounded, so a thread that died while holding the scan left every
/// later caller waiting forever.
const REFERENCE_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a caller actually waits for a shared transpose. Tests use a short
/// wait so the timeout path does not have to sleep for seconds.
fn reference_wait_timeout() -> Duration {
    if cfg!(test) {
        Duration::from_millis(50)
    } else {
        REFERENCE_WAIT_TIMEOUT
    }
}

#[derive(Default)]
struct ReferenceCache {
    /// Full per-recording map for small packs (`rows <= TRANSPOSE_ROW_LIMIT`).
    full: Option<HashMap<i64, Vec<(i32, u32)>>>,
    /// On-demand transposes for large packs, most recently used first. Every
    /// hit moves its recording back to the front (true LRU, not insertion
    /// order), and the cache holds `REFERENCE_RECENT` entries.
    recent: VecDeque<(i64, Vec<(i32, u32)>)>,
    /// Recordings whose transpose is running right now. A second worker asking
    /// for the same recording waits on `ready` instead of scanning again.
    pending: HashSet<i64>,
    /// A small pack's full map is being built by one worker; other openers wait.
    building_full: bool,
}

struct SharedReference {
    cache: Mutex<ReferenceCache>,
    ready: Condvar,
    #[cfg(test)]
    scans: std::sync::atomic::AtomicUsize,
}

impl SharedReference {
    fn lock(&self) -> std::sync::MutexGuard<'_, ReferenceCache> {
        self.cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl ReferenceKey {
    fn of(path: &Path, postings: &Npy) -> Self {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Self {
            path,
            len: postings.len,
            data: postings.data,
        }
    }
}

static REFERENCE_CACHES: OnceLock<Mutex<HashMap<ReferenceKey, Weak<SharedReference>>>> =
    OnceLock::new();

fn new_shared_reference() -> Arc<SharedReference> {
    Arc::new(SharedReference {
        cache: Mutex::new(ReferenceCache::default()),
        ready: Condvar::new(),
        #[cfg(test)]
        scans: std::sync::atomic::AtomicUsize::new(0),
    })
}

fn shared_reference_cache(key: ReferenceKey) -> Arc<SharedReference> {
    let registry = REFERENCE_CACHES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = registry.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(shared) = guard.get(&key).and_then(Weak::upgrade) {
        return shared;
    }
    let shared = new_shared_reference();
    guard.insert(key, Arc::downgrade(&shared));
    shared
}

impl Compact {
    pub fn open(
        path: &Path,
        database: &Path,
        metadata: &crate::sqlite::Db,
        signature: &str,
        cap: usize,
    ) -> Result<Self> {
        Self::open_with_policy(path, database, metadata, signature, cap, true)
    }

    /// L02: open a compact index for the realtime (player) thread. The
    /// instance may not transpose recordings out of the forward index and may
    /// not wait for a background reference scan while opening or querying.
    pub fn open_for_player(
        path: &Path,
        database: &Path,
        metadata: &crate::sqlite::Db,
        signature: &str,
        cap: usize,
    ) -> Result<Self> {
        Self::open_with_policy(path, database, metadata, signature, cap, false)
    }

    fn open_with_policy(
        path: &Path,
        database: &Path,
        metadata: &crate::sqlite::Db,
        signature: &str,
        cap: usize,
        scan_allowed: bool,
    ) -> Result<Self> {
        let resolve = |leaf: &str| -> Result<PathBuf> {
            if path.is_dir() {
                return Ok(path.join(leaf));
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let prefix = name
                .strip_suffix(".index.json")
                .filter(|s| !s.is_empty())
                .ok_or("Expected a compact directory or *.index.json")?;
            Ok(path.with_file_name(format!("{prefix}.{leaf}")))
        };
        let index: Index = crate::library::read_json(&resolve("index.json")?)?;
        if crate::library::signature_values(&index.signature)?
            != crate::library::signature_values(signature)?
            || index.cap != cap
            || index.storage != "packed32"
            || !(1..32).contains(&index.frame_bits)
        {
            return Err("Incompatible compact index parameters".into());
        }

        let stat = fs::metadata(database)?;
        let mut metadata_sha256 = None;
        let valid = match index.binding.as_deref() {
            Some("metadata_sha256") => {
                if index.metadata_bytes != Some(stat.len()) {
                    false
                } else {
                    let digest = sha256(database)?;
                    let matches = index.metadata_sha256.as_deref() == Some(digest.as_str());
                    if matches {
                        metadata_sha256 = Some(digest);
                    }
                    matches
                }
            }
            Some("resource_revision") => {
                let mut matches = index.source_bytes == Some(stat.len());
                for (key, expected) in [
                    ("resource_id", index.resource_id),
                    ("audio_revision", index.audio_revision),
                    ("postings_revision", index.postings_revision),
                ] {
                    matches &=
                        expected.is_some() && crate::library::metadata(metadata, key)? == expected;
                }
                matches
            }
            None => {
                let modified = stat
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos();
                index.source_bytes == Some(stat.len()) && index.source_mtime_ns == Some(modified)
            }
            _ => return Err("Unknown compact index binding".into()),
        };
        if !valid {
            return Err("Compact index does not match its SQLite database".into());
        }

        let counts = Npy::open(&resolve("counts.npy")?, &[2, 4])?.read_all(HASHES)?;
        let offsets = Npy::open(&resolve("offsets.npy")?, &[4, 8])?.read_all(HASHES + 1)?;
        let packed_path = resolve("packed.npy")?;
        let postings = Npy::open(&packed_path, &[4])?;
        let reference_key = ReferenceKey::of(&packed_path, &postings);
        if offsets[0] != 0 || offsets[HASHES] != postings.len {
            return Err("Incomplete compact postings".into());
        }
        for (hash, pair) in offsets.windows(2).enumerate() {
            let expected = if index.full_postings || counts[hash] <= cap as u64 {
                counts[hash]
            } else {
                0
            };
            if pair[1].checked_sub(pair[0]) != Some(expected) {
                return Err(format!("Invalid offsets for compact hash {hash}").into());
            }
        }
        let mut compact = Self {
            counts,
            offsets,
            postings,
            frame_bits: index.frame_bits,
            metadata_sha256,
            source_rows: index.source_rows,
            source_sha256: index.source_sha256,
            full_postings: index.full_postings,
            shared_reference: shared_reference_cache(reference_key),
            scan_allowed,
            scratch: Vec::new(),
        };
        // L02: the player thread never joins a background reference scan, not
        // even while opening; it only reads what is already cached.
        if scan_allowed {
            compact.prepare_reference_cache();
        }
        Ok(compact)
    }

    /// Forbid the on-demand full-library transpose for this instance.
    ///
    /// K03: the player thread calls this. Rows that are already cached (the
    /// shared full map of a small pack, or a recording another thread already
    /// transposed) are still served; only the whole-library pass is refused.
    pub fn forbid_reference_scan(&mut self) {
        self.scan_allowed = false;
    }

    /// Populate the shared full map once for a small full-postings index.
    /// Large indices skip this and transpose per recording on demand.
    fn prepare_reference_cache(&mut self) {
        if !self.scan_allowed || !self.full_postings || self.postings.values() > TRANSPOSE_ROW_LIMIT
        {
            return;
        }
        {
            let shared = Arc::clone(&self.shared_reference);
            let mut guard = shared.lock();
            // K03: bounded wait. The builder may die mid-way; a player thread
            // that waits forever on it would take the whole audio path down.
            while guard.building_full {
                let (next, timeout) = shared
                    .ready
                    .wait_timeout(guard, reference_wait_timeout())
                    .unwrap_or_else(|poison| poison.into_inner());
                guard = next;
                if timeout.timed_out() && guard.building_full {
                    // Give up on the shared full map: the caller falls back to
                    // the per-recording path.
                    return;
                }
            }
            if guard.full.is_some() {
                return;
            }
            guard.building_full = true;
        }
        let built = self.build_reference_index();
        let mut guard = self.shared_reference.lock();
        guard.building_full = false;
        if let Some(index) = built {
            guard.full = Some(index);
        }
        self.shared_reference.ready.notify_all();
    }

    /// Gather every recording's reference rows in one pass over the packed
    /// array.
    ///
    /// The forward index groups rows by hash, so a recording's own rows are
    /// scattered through it (upstream `compact_postings.py:162-179`). The
    /// bucket pointer only moves forward while the scan does, which keeps the
    /// pass linear in the number of postings.
    ///
    /// An index this large is not worth holding in memory twice, and the
    /// confirmation path cannot afford a per-recording scan anyway, so those
    /// packs serve no reference rows — the same as before this path existed.
    fn build_reference_index(&mut self) -> Option<HashMap<i64, Vec<(i32, u32)>>> {
        if !self.full_postings {
            return None;
        }
        let mask = (1u32 << self.frame_bits) - 1;
        let total = self.postings.values();
        let mut index: HashMap<i64, Vec<(i32, u32)>> = HashMap::new();
        let mut position = 0u64;
        let mut bucket = 0usize;
        const BLOCK: u64 = 1 << 20;
        while position < total {
            let count = BLOCK.min(total - position) as usize;
            let Ok(values) = self.postings.read_u32_range(position, count) else {
                return None;
            };
            for (offset, packed) in values.iter().enumerate() {
                let at = position + offset as u64;
                while bucket + 1 < self.offsets.len() && self.offsets[bucket + 1] <= at {
                    bucket += 1;
                }
                let value = *packed;
                let track = i64::from(value >> self.frame_bits);
                let frame = value & mask;
                index
                    .entry(track)
                    .or_default()
                    .push((frame as i32, bucket as u32));
            }
            position += count as u64;
        }
        for rows in index.values_mut() {
            rows.sort_unstable();
        }
        Some(index)
    }

    /// Look one hash up inside a candidate set, the way upstream
    /// `compact_postings.py:137-149` does it.
    ///
    /// Two differences from `lookup`: the `cap` is compared against the rows
    /// **inside the set**, and rows are found by binary search per recording
    /// because the packed values are sorted by `(track << frame_bits) | frame`.
    /// A globally hot hash that the plain lookup has to skip can still be the
    /// most informative one inside a conversation.
    pub fn lookup_scoped(
        &mut self,
        hash: u32,
        cap: usize,
        tracks: &[i64],
        output: &mut Vec<(i64, i64)>,
    ) -> Result<()> {
        let hash = hash as usize;
        let Some(&count) = self.counts.get(hash) else {
            return Ok(());
        };
        if count == 0 || tracks.is_empty() {
            return Ok(());
        }
        let start = self.postings.data + self.offsets[hash] * 4;
        let count = count as usize;
        // 复用实例上的临时缓冲，避免每个 hash 都新分配一条 `Vec<u32>`。
        // 查询链一次要过几十到几百个 hash，这个分配会反复进分配器。
        self.scratch.clear();
        self.scratch.reserve(count);
        if let Some(bytes) = self.postings.bytes(start, count * 4) {
            self.scratch.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_le_bytes(*bytes)),
            );
        } else {
            self.postings.file.seek(SeekFrom::Start(start))?;
            let mut bytes = vec![0; count * 4];
            self.postings.file.read_exact(&mut bytes)?;
            self.scratch.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_le_bytes(*bytes)),
            );
        }
        scoped_rows(&self.scratch, self.frame_bits, cap, tracks, output);
        Ok(())
    }

    /// Reference rows for one known recording, taken from the index that was
    /// gathered when this compact index was opened.
    ///
    /// This is upstream `compact_postings.py:162-196`: the forward index only
    /// groups rows by hash, so a recording's own rows have to be transposed out
    /// of it. A compact pack that ships no per-track index can therefore still
    /// confirm a known recording instead of losing every candidate for a
    /// missing reference.
    ///
    /// Rows are `(frame, hash)`, the order the reference readers expect.
    pub fn reference_rows(&mut self, track: i64, first: i64, last: i64) -> Result<Vec<(i32, u32)>> {
        if !self.full_postings {
            return Err("Reference recovery requires all source postings".into());
        }
        if track < 0 || first > last {
            return Ok(Vec::new());
        }
        let first = first.max(0);
        let last = last.min(i64::from((1u32 << self.frame_bits) - 1));
        if first > last {
            return Ok(Vec::new());
        }
        let rows: Vec<(i32, u32)> = {
            let shared = Arc::clone(&self.shared_reference);
            let mut guard = shared.lock();
            loop {
                if let Some(full) = &guard.full {
                    break full.get(&track).cloned().unwrap_or_default();
                }
                if let Some(position) = guard.recent.iter().position(|(id, _)| *id == track) {
                    // True LRU: a hit becomes the most recently used entry.
                    let entry = guard.recent.remove(position).expect("found above");
                    let rows = entry.1.clone();
                    guard.recent.push_front(entry);
                    break rows;
                }
                if !self.scan_allowed {
                    // K03/L02: no whole-library pass on this thread, and no
                    // waiting for a background scan either. A player thread
                    // that blocked on another thread's transpose would stall
                    // the audio path, so the rows are simply unavailable here.
                    // A pack that ships a per-recording index (or rows already
                    // in the shared cache above) never reaches this branch.
                    return Err("Reference scan is not allowed on this thread".into());
                }
                if guard.pending.contains(&track) {
                    // Single-flight: whoever is scanning this recording will
                    // insert it; wake up and re-check the cache. The wait is
                    // bounded (K03): a scanner that dies must not leave every
                    // later caller waiting forever.
                    let (next, timeout) = shared
                        .ready
                        .wait_timeout(guard, reference_wait_timeout())
                        .unwrap_or_else(|poison| poison.into_inner());
                    guard = next;
                    if timeout.timed_out() && guard.pending.contains(&track) {
                        return Err("Timed out waiting for the shared reference scan".into());
                    }
                    continue;
                }
                guard.pending.insert(track);
                drop(guard);
                let scanned = self.scan_reference_track(track);
                let mut guard = shared.lock();
                guard.pending.remove(&track);
                match scanned {
                    Ok(rows) => {
                        guard.recent.push_front((track, rows.clone()));
                        while guard.recent.len() > REFERENCE_RECENT {
                            guard.recent.pop_back();
                        }
                        shared.ready.notify_all();
                        break rows;
                    }
                    Err(error) => {
                        shared.ready.notify_all();
                        return Err(error);
                    }
                }
            }
        };
        Ok(rows
            .into_iter()
            .filter(|(frame, _)| i64::from(*frame) >= first && i64::from(*frame) <= last)
            .collect())
    }

    /// Transpose one recording out of the forward hash-grouped index without
    /// materialising the whole library. This is upstream
    /// `compact_postings.py:_load_reference_track`.
    fn scan_reference_track(&mut self, track: i64) -> Result<Vec<(i32, u32)>> {
        #[cfg(test)]
        self.shared_reference
            .scans
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let highest = i64::from(u32::MAX >> self.frame_bits);
        if !(0..=highest).contains(&track) {
            return Ok(Vec::new());
        }
        let mask = (1u32 << self.frame_bits) - 1;
        let total = self.postings.values();
        let mut rows = Vec::new();
        let mut position = 0u64;
        let mut bucket = 0usize;
        const BLOCK: u64 = 1 << 20;
        while position < total {
            let count = BLOCK.min(total - position) as usize;
            let values = self.postings.read_u32_range(position, count)?;
            for (offset, packed) in values.iter().enumerate() {
                let at = position + offset as u64;
                while bucket + 1 < self.offsets.len() && self.offsets[bucket + 1] <= at {
                    bucket += 1;
                }
                if i64::from(*packed >> self.frame_bits) == track {
                    rows.push(((*packed & mask) as i32, bucket as u32));
                }
            }
            position += count as u64;
        }
        rows.sort_unstable();
        Ok(rows)
    }

    /// Whether this index can serve reference rows at all.
    pub fn serves_reference_rows(&self) -> bool {
        self.full_postings
    }

    pub fn lookup(&mut self, hash: u32, cap: usize, output: &mut Vec<(i64, i64)>) -> Result<()> {
        let hash = hash as usize;
        let Some(&count) = self.counts.get(hash) else {
            return Ok(());
        };
        if count == 0 || count > cap as u64 {
            return Ok(());
        }
        let mask = (1u32 << self.frame_bits) - 1;
        let start = self.postings.data + self.offsets[hash] * 4;
        let count = count as usize;
        if let Some(bytes) = self.postings.bytes(start, count * 4) {
            output.extend(bytes.as_chunks::<4>().0.iter().map(|&bytes| {
                let packed = u32::from_le_bytes(bytes);
                (
                    i64::from(packed >> self.frame_bits),
                    i64::from(packed & mask),
                )
            }));
            return Ok(());
        }
        self.postings.file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; count * 4];
        self.postings.file.read_exact(&mut bytes)?;
        output.extend(bytes.as_chunks::<4>().0.iter().map(|&bytes| {
            let packed = u32::from_le_bytes(bytes);
            (
                i64::from(packed >> self.frame_bits),
                i64::from(packed & mask),
            )
        }));
        Ok(())
    }
}

/// Pick the rows that belong to `tracks` out of one hash's posting list.
///
/// The list is sorted by `(track << frame_bits) | frame`, so each recording is
/// a contiguous run found by binary search — no scan over the whole list.
/// `cap` is compared against the rows **inside** the set, which is the upstream
/// scoped rule (`compact_postings.py:146-147`): a crowded hash in the library
/// can still be a sparse, decisive one inside a conversation. Over budget
/// leaves `output` empty, exactly like the plain lookup.
pub(crate) fn scoped_rows(
    rows: &[u32],
    frame_bits: u32,
    cap: usize,
    tracks: &[i64],
    output: &mut Vec<(i64, i64)>,
) {
    let mask = (1u32 << frame_bits) - 1;
    let highest = i64::from(u32::MAX >> frame_bits);
    let mut kept = 0usize;
    for &track in tracks {
        if track < 0 || track > highest {
            continue;
        }
        let low = (track as u32) << frame_bits;
        let high = low | mask;
        let begin = rows.partition_point(|&value| value < low);
        let end = rows.partition_point(|&value| value <= high);
        kept += end - begin;
        if kept > cap {
            output.clear();
            return;
        }
        output.extend(
            rows[begin..end]
                .iter()
                .map(|&packed| (track, i64::from(packed & mask))),
        );
    }
}

pub(crate) struct Npy {
    file: File,
    pub(crate) data: u64,
    pub(crate) len: u64,
    width: usize,
    /// Zero-copy view of the whole file. Upstream `compact_postings.py:122-125`
    /// loads the arrays with `mmap_mode='r'`, so a lookup is a slice instead of a
    /// seek+read syscall per hash.
    map: Option<Mmap>,
}

impl Npy {
    pub(crate) fn open(path: &Path, widths: &[usize]) -> Result<Self> {
        let mut file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut magic = [0u8; 8];
        file.read_exact(&mut magic)?;
        if &magic[..6] != b"\x93NUMPY" {
            return Err(format!("{}: invalid NumPy header", path.display()).into());
        }
        let mut header_size = [0; 4];
        match magic[6] {
            1 => file.read_exact(&mut header_size[..2])?,
            2 | 3 => file.read_exact(&mut header_size)?,
            _ => return Err("Unknown NPY version".into()),
        }
        let header_size = u32::from_le_bytes(header_size) as usize;
        if header_size > 16 * 1024 {
            return Err("Oversized NPY header".into());
        }
        let mut header = vec![0; header_size];
        file.read_exact(&mut header)?;
        let header = std::str::from_utf8(&header)?;
        let field = |name| {
            header
                .split_once(name)
                .and_then(|(_, tail)| tail.split_once(':'))
                .map(|(_, value)| value.trim_start())
        };
        let descriptor = field("'descr'")
            .and_then(|value| value.strip_prefix('\''))
            .and_then(|value| value.split_once('\''))
            .map(|(value, _)| value)
            .ok_or("Missing NPY dtype")?;
        let width: usize = descriptor
            .strip_prefix("<u")
            .ok_or("Expected little-endian unsigned NPY values")?
            .parse()?;
        if !widths.contains(&width)
            || !field("'fortran_order'").is_some_and(|value| value.starts_with("False"))
        {
            return Err("Unexpected NPY layout".into());
        }
        let shape = field("'shape'")
            .and_then(|value| value.strip_prefix('('))
            .and_then(|value| value.split_once(')'))
            .map(|(value, _)| value.trim())
            .ok_or("Missing NPY shape")?;
        let len: u64 = shape
            .strip_suffix(',')
            .ok_or("Expected one-dimensional NPY array")?
            .trim()
            .parse()?;
        let data = file.stream_position()?;
        let size = len
            .checked_mul(width as u64)
            .and_then(|len| len.checked_add(data))
            .ok_or("NPY size overflow")?;
        if file.metadata()?.len() != size {
            return Err("Truncated or oversized NPY data".into());
        }
        // SAFETY: the file only grows through a full re-import that replaces it
        // on disk; the mapping is read-only and the size was just validated.
        let map = unsafe { Mmap::map(&file) }.ok();
        Ok(Self {
            file,
            data,
            len,
            width,
            map,
        })
    }

    /// A read-only slice into the mapped file, when memory mapping is available.
    fn bytes(&self, offset: u64, length: usize) -> Option<&[u8]> {
        let map = self.map.as_ref()?;
        let start = usize::try_from(offset).ok()?;
        map.get(start..start.checked_add(length)?)
    }

    /// Number of values in the array (its declared element count).
    pub(crate) fn values(&self) -> u64 {
        self.len
    }

    /// Read `count` little-endian `u32` values starting at value index `start`.
    ///
    /// Slices the read-only mapping when it exists (no per-hash seek+read, the
    /// way upstream `compact_postings.py:122-125` works off `mmap_mode='r'`),
    /// and falls back to a single seek+read when mapping is unavailable. The
    /// caller validates the array width as `<u4` at open time, so every stride
    /// here is four bytes.
    pub(crate) fn read_u32_range(&mut self, start: u64, count: usize) -> Result<Vec<u32>> {
        debug_assert_eq!(self.width, 4);
        let end = start
            .checked_add(count as u64)
            .ok_or("NPY range overflow")?;
        if end > self.len {
            return Err("NPY range outside the array".into());
        }
        let offset = self.data + start * self.width as u64;
        let length = count * self.width;
        if let Some(bytes) = self.bytes(offset, length) {
            return Ok(bytes
                .chunks_exact(4)
                .map(|chunk| u32::from_le_bytes(chunk.try_into().expect("four bytes")))
                .collect());
        }
        self.file.seek(SeekFrom::Start(offset))?;
        let mut buffer = vec![0u8; length];
        self.file.read_exact(&mut buffer)?;
        Ok(buffer
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().expect("four bytes")))
            .collect())
    }

    pub(crate) fn read_all(mut self, expected: usize) -> Result<Vec<u64>> {
        if self.len != expected as u64 {
            return Err("Unexpected NPY array length".into());
        }
        let mut bytes = vec![0; expected * self.width];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes
            .chunks_exact(self.width)
            .map(|bytes| {
                let mut value = [0; 8];
                value[..bytes.len()].copy_from_slice(bytes);
                u64::from_le_bytes(value)
            })
            .collect())
    }
}

#[derive(Deserialize)]
struct TrackManifest {
    version: u32,
    metadata_sha256: String,
    rows: u64,
    source_sha256: Option<String>,
    track_slots: u32,
    pages_per_track: Option<u32>,
    maximum_frame: Option<u64>,
}

pub struct TrackIndex {
    version: u32,
    slots: u32,
    pages: u32,
    offsets: Vec<u32>,
    packed: Npy,
}

impl TrackIndex {
    pub fn open(path: &Path, compact: &Compact) -> Result<Self> {
        let digest = compact
            .metadata_sha256
            .as_deref()
            .ok_or("Track postings require a metadata checksum binding")?;
        let source_rows = compact
            .source_rows
            .ok_or("Track postings require the candidate row count")?;
        let resolve = |leaf: &str| -> Result<PathBuf> {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let prefix = name
                .strip_suffix("index.json")
                .filter(|prefix| prefix.ends_with('.') && !prefix.is_empty())
                .ok_or("Expected a *.index.json track posting file")?;
            Ok(path.with_file_name(format!("{prefix}{leaf}")))
        };
        let manifest: TrackManifest = crate::library::read_json(path)?;
        let pages = if manifest.version == 1 {
            1
        } else if manifest.version == 2 {
            let maximum = manifest
                .maximum_frame
                .ok_or("Missing track posting frame count")?;
            let pages = manifest
                .pages_per_track
                .ok_or("Missing track posting pages")?;
            if pages < 1 || u64::from(pages) != maximum / 4096 + 1 {
                return Err("Bad track posting page layout".into());
            }
            pages
        } else {
            return Err("Unsupported track posting version".into());
        };
        if manifest.metadata_sha256 != digest
            || manifest.rows != source_rows
            || (manifest.version == 2
                && compact.source_sha256.is_some()
                && manifest.source_sha256 != compact.source_sha256)
        {
            return Err("Track postings differ from the candidate index".into());
        }
        let slots = u64::from(manifest.track_slots);
        let offset_count = slots * u64::from(pages) + 1;
        if offset_count > 50_000_000 {
            return Err("Track posting offset table is too large".into());
        }
        let offsets = Npy::open(&resolve("offsets.npy")?, &[4])?.read_all(offset_count as usize)?;
        if offsets.iter().any(|value| *value > u64::from(u32::MAX))
            || offsets.first() != Some(&0)
            || offsets.last() != Some(&manifest.rows)
            || offsets.windows(2).any(|pair| pair[1] < pair[0])
        {
            return Err("Incomplete track posting offsets".into());
        }
        let packed = Npy::open(&resolve("packed.npy")?, &[4])?;
        if packed.len != manifest.rows {
            return Err("Incomplete track posting rows".into());
        }
        Ok(Self {
            version: manifest.version,
            slots: manifest.track_slots,
            pages,
            offsets: offsets.into_iter().map(|value| value as u32).collect(),
            packed,
        })
    }

    pub fn rows(&mut self, track: i64, first: i64, last: i64) -> Result<Vec<(i32, u32)>> {
        let max_frame = i64::from(self.pages) * 4096 - 1;
        let first = first.clamp(0, max_frame);
        let last = last.clamp(0, max_frame);
        if track < 0 || track >= i64::from(self.slots) || last < first {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let mut page = first / 4096;
        while page <= last / 4096 {
            let slot = track as usize * self.pages as usize + page as usize;
            let start = u64::from(self.offsets[slot]);
            let end = u64::from(self.offsets[slot + 1]);
            let values = self.read_page(start, end)?;
            let base = page * 4096;
            let low = ((first - base).clamp(0, 4095) as u32) << 20;
            let high = (((last - base).clamp(0, 4095) as u32) << 20) | ((1 << 20) - 1);
            let from = values.partition_point(|value| *value < low);
            let to = values.partition_point(|value| *value <= high);
            for value in &values[from..to] {
                found.push((
                    ((value >> 20) as i64 + base) as i32,
                    value & ((1 << 20) - 1),
                ));
            }
            page += 1;
        }
        if self.version == 2 {
            found.sort_unstable_by_key(|&(time, hash)| (hash, time));
        }
        Ok(found)
    }

    fn read_page(&mut self, start: u64, end: u64) -> Result<Vec<u32>> {
        if end < start || end > self.packed.len {
            return Err("Track posting page is outside the packed rows".into());
        }
        let count = (end - start) as usize;
        self.packed
            .file
            .seek(SeekFrom::Start(self.packed.data + start * 4))?;
        let mut bytes = vec![0; count * 4];
        self.packed.file.read_exact(&mut bytes)?;
        Ok(bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().expect("four bytes")))
            .collect())
    }
}

fn sha256(path: &Path) -> Result<String> {
    let mut input = File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut input, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_npy(path: &Path, values: &[u32]) {
        let header = format!(
            "{{'descr': '<u4', 'fortran_order': False, 'shape': ({},), }}",
            values.len()
        );
        let mut text = header.into_bytes();
        text.push(b'\n');
        let mut file = File::create(path).unwrap();
        file.write_all(b"\x93NUMPY").unwrap();
        file.write_all(&[1, 0]).unwrap();
        file.write_all(&(text.len() as u16).to_le_bytes()).unwrap();
        file.write_all(&text).unwrap();
        for value in values {
            file.write_all(&value.to_le_bytes()).unwrap();
        }
    }

    #[test]
    fn a_mapped_npy_slices_without_seeking() {
        let dir = std::env::temp_dir().join(format!("hearclear-npy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("packed.npy");
        write_npy(&path, &[1, 2, 3, 4]);
        let npy = Npy::open(&path, &[4]).unwrap();
        assert_eq!(npy.len, 4);
        // 第三、第四个值（跳过第一个 u32 的数据偏移）。
        let Some(bytes) = npy.bytes(npy.data + 4, 8) else {
            // 沙箱里映射不可用时退回 seek+read，这条测试就不再断言切片。
            return;
        };
        assert_eq!(bytes, [2u8, 0, 0, 0, 3, 0, 0, 0]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 范围查询只留范围内的行，且 `cap` 按范围内的行数算。
    ///
    /// 上游 `compact_postings.py:137-149`：全局太挤的哈希，在某个对话里可能
    /// 一点都不挤，不能因为整库口径把它整条丢掉。
    #[test]
    fn a_scoped_lookup_keeps_hash_rows_the_plain_lookup_drops() {
        // 5 行、3 条录音：0 有 3 行、1 有 1 行、2 有 1 行，按 packed 升序。
        let mut rows = Vec::new();
        for (track, frame) in [(0u32, 10u32), (0, 20), (0, 30), (1, 10), (2, 10)] {
            rows.push((track << 10) | frame);
        }
        let mut out = Vec::new();
        // cap = 3：整条 5 行超了（普通 lookup 直接丢），但只看 2 号轨只有 1 行。
        scoped_rows(&rows, 10, 3, &[2], &mut out);
        assert_eq!(out, vec![(2, 10)]);
        out.clear();
        scoped_rows(&rows, 10, 4, &[0, 1], &mut out);
        assert_eq!(out.len(), 4);
        // 范围内超预算：整条作废，与普通 lookup 同一口径。
        out.clear();
        scoped_rows(&rows, 10, 2, &[0, 1], &mut out);
        assert!(out.is_empty());
        // 超出帧位能表示的录音直接跳过，不 panic。
        out.clear();
        scoped_rows(&rows, 10, 8, &[-1, 4_000_000, 1], &mut out);
        assert_eq!(out, vec![(1, 10)]);
    }

    /// 紧凑索引按哈希分组存着全部源行时，可以就地转置出某一条录音的参考行。
    ///
    /// 上游 `compact_postings.py:162-196`：正向索引只按哈希分组，所以一条录音
    /// 的参考行要按需扫一遍紧凑数组才能取出来。没有这一步，紧凑版资源库的每个
    /// 候选都会因为「没有参考行」被丢掉——这正是路人不出字幕的样子。
    #[test]
    fn a_compact_index_transposes_one_recordings_reference_rows() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-ref-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("packed.npy");
        // 哈希 5 有 0 号轨第 10 帧、1 号轨第 20 帧；哈希 7 有 1 号轨第 30 帧。
        let frame_bits = 10;
        let packed = vec![
            (0u32 << frame_bits) | 10,
            (1u32 << frame_bits) | 20,
            (1u32 << frame_bits) | 30,
        ];
        write_npy(&path, &packed);
        let mut counts = vec![0u64; HASHES];
        counts[5] = 2;
        counts[7] = 1;
        let mut offsets = vec![0u64; HASHES + 1];
        for hash in 0..HASHES {
            offsets[hash + 1] = offsets[hash] + counts[hash];
        }
        let mut compact = Compact {
            counts,
            offsets,
            postings: Npy::open(&path, &[4]).unwrap(),
            frame_bits,
            metadata_sha256: None,
            source_rows: None,
            source_sha256: None,
            full_postings: true,
            shared_reference: new_shared_reference(),
            scan_allowed: true,
            scratch: Vec::new(),
        };
        assert!(compact.serves_reference_rows());
        let rows = compact.reference_rows(1, 0, 100).unwrap();
        assert_eq!(rows, vec![(20, 5), (30, 7)]);
        // 帧范围只留范围内���。
        let rows = compact.reference_rows(1, 25, 100).unwrap();
        assert_eq!(rows, vec![(30, 7)]);
        // 另一条录音的行不被混进来。
        let rows = compact.reference_rows(0, 0, 100).unwrap();
        assert_eq!(rows, vec![(10, 5)]);
        // 不存在的录音没有行，但不算错误。
        assert!(compact.reference_rows(2, 0, 100).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 索引不含全部源行时不能转置：这种索引本来就丢了被截断的哈希的行，
    /// 转出来的「参考行」会少于真实行数，宁可报缺失也不能给假的。
    #[test]
    fn a_compact_index_without_all_rows_refuses_to_transpose() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-partial-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("packed.npy");
        write_npy(&path, &[(0u32 << 10) | 10]);
        let mut counts = vec![0u64; HASHES];
        counts[5] = 1;
        let mut offsets = vec![0u64; HASHES + 1];
        for hash in 0..HASHES {
            offsets[hash + 1] = offsets[hash] + counts[hash];
        }
        let mut compact = Compact {
            counts,
            offsets,
            postings: Npy::open(&path, &[4]).unwrap(),
            frame_bits: 10,
            metadata_sha256: None,
            source_rows: None,
            source_sha256: None,
            full_postings: false,
            shared_reference: new_shared_reference(),
            scan_allowed: true,
            scratch: Vec::new(),
        };
        assert!(!compact.serves_reference_rows());
        assert!(compact.reference_rows(0, 0, 100).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    fn compact_for_lru(dir: &Path) -> Compact {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("packed.npy");
        let frame_bits = 10;
        // Tracks 1, 2, 3 each have one reference row.
        let packed = vec![
            (1u32 << frame_bits) | 10,
            (2u32 << frame_bits) | 20,
            (3u32 << frame_bits) | 30,
        ];
        write_npy(&path, &packed);
        let mut counts = vec![0u64; HASHES];
        counts[5] = 1;
        counts[6] = 1;
        counts[7] = 1;
        let mut offsets = vec![0u64; HASHES + 1];
        for hash in 0..HASHES {
            offsets[hash + 1] = offsets[hash] + counts[hash];
        }
        Compact {
            counts,
            offsets,
            postings: Npy::open(&path, &[4]).unwrap(),
            frame_bits,
            metadata_sha256: None,
            source_rows: None,
            source_sha256: None,
            full_postings: true,
            shared_reference: new_shared_reference(),
            scan_allowed: true,
            scratch: Vec::new(),
        }
    }

    /// J02: the on-demand reference cache is a true LRU (a hit moves the
    /// recording to the front, so the least recently used one is evicted).
    #[test]
    fn j02_reference_cache_moves_hits_to_the_front() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-lru-{}", std::process::id()));
        let mut compact = compact_for_lru(&dir);
        compact.reference_rows(1, 0, 100).unwrap();
        compact.reference_rows(2, 0, 100).unwrap();
        // Hit both in turn so 2 is most recent and 1 is least recent.
        compact.reference_rows(1, 0, 100).unwrap();
        compact.reference_rows(2, 0, 100).unwrap();
        let ids = |compact: &Compact| -> Vec<i64> {
            compact
                .shared_reference
                .lock()
                .recent
                .iter()
                .map(|(id, _)| *id)
                .collect()
        };
        assert_eq!(
            ids(&compact),
            vec![2, 1],
            "a hit moves the entry to the front"
        );
        compact.reference_rows(3, 0, 100).unwrap();
        assert_eq!(
            ids(&compact),
            vec![3, 2],
            "least recently used entry is evicted"
        );
        assert_eq!(
            compact
                .shared_reference
                .scans
                .load(std::sync::atomic::Ordering::SeqCst),
            3
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// K03: 主线程禁止整库转置：已缓存的行照常给，没缓存的录音直接报不可用，
    /// 不去扫整个倒排数组。
    #[test]
    fn k03_forbidden_scan_refuses_the_whole_library_transpose() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-forbid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // 后台线程先把录音 1 转置进共享缓存。
        let mut warm = compact_for_lru(&dir.join("warm"));
        let shared = Arc::clone(&warm.shared_reference);
        assert_eq!(warm.reference_rows(1, 0, 100).unwrap(), vec![(10, 5)]);

        // Windows 不允许在文件仍被映射时重建同名文件，两份 Compact 各用各的目录。
        let mut player = compact_for_lru(&dir.join("player"));
        player.shared_reference = Arc::clone(&shared);
        player.forbid_reference_scan();

        assert_eq!(
            player.reference_rows(1, 0, 100).unwrap(),
            vec![(10, 5)],
            "cached rows are still served"
        );
        let error = player.reference_rows(2, 0, 100).unwrap_err();
        assert!(
            error.to_string().contains("not allowed"),
            "unexpected error: {error}"
        );
        assert_eq!(
            shared.scans.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the forbidden instance must not scan"
        );
        drop(player);
        drop(warm);
        let _ = fs::remove_dir_all(&dir);
    }

    /// K03: 扫描线程中途死掉不能让等待者永久挂起：等待有上限，超时报错。
    #[test]
    fn k03_a_stuck_scanner_times_out_instead_of_waiting_forever() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-stuck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut compact = compact_for_lru(&dir);
        // 模拟一个拿了 pending 就再也没回来的扫描线程。
        compact.shared_reference.lock().pending.insert(1);
        let started = std::time::Instant::now();
        let error = compact.reference_rows(1, 0, 100).unwrap_err();
        assert!(
            error.to_string().contains("Timed out"),
            "unexpected error: {error}"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = fs::remove_dir_all(&dir);
    }

    /// J02: concurrent askers for the same recording share one transpose
    /// (single-flight), and both receive the same reference rows.
    #[test]
    fn j02_concurrent_reference_scans_are_deduplicated() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-flight-{}", std::process::id()));
        let probe = compact_for_lru(&dir);
        let shared = Arc::clone(&probe.shared_reference);
        drop(probe);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = dir.clone();
            let shared = Arc::clone(&shared);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut compact = compact_for_lru(&dir);
                compact.shared_reference = shared;
                barrier.wait();
                compact.reference_rows(1, 0, 100).unwrap()
            }));
        }
        let first = handles.remove(0).join().unwrap();
        let second = handles.remove(0).join().unwrap();
        assert_eq!(first, vec![(10, 5)]);
        assert_eq!(first, second);
        assert_eq!(
            shared.scans.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the recording is transposed once for both workers"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// L02: the player-thread instance never waits for a background reference
    /// scan: even while another thread holds the recording in `pending`, the
    /// forbidden instance returns immediately instead of blocking on `ready`.
    #[test]
    fn l02_forbidden_player_never_waits_for_a_background_scan() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-compact-l02-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut player = compact_for_lru(&dir);
        let shared = Arc::clone(&player.shared_reference);
        player.forbid_reference_scan();
        // A background scan is in flight for track 1 and has not published yet.
        shared.lock().pending.insert(1);
        let started = std::time::Instant::now();
        let error = player.reference_rows(1, 0, 100).unwrap_err();
        assert!(
            error.to_string().contains("not allowed"),
            "unexpected error: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(20),
            "the player thread must not wait for the background scan: {:?}",
            started.elapsed()
        );
        // Rows already in the shared cache are still served without scanning.
        shared.lock().pending.remove(&1);
        shared.lock().recent.push_front((1, vec![(10, 5)]));
        assert_eq!(player.reference_rows(1, 0, 100).unwrap(), vec![(10, 5)]);
        let _ = fs::remove_dir_all(&dir);
    }
}
