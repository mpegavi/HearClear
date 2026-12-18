//! Reference index for the rolling session layer.
//!
//! `stream_extract::Extractor` turns PCM into `(hash, anchor)` coordinates, and
//! `rolling_votes::RollingVotes` compares live coordinates against reference
//! ones. The library ships a postings index built by the *windowed* analyzer,
//! whose peak geometry (five peaks per frame, pairs up to 63 frames apart) is a
//! different coordinate system, so a session cannot vote against it.
//!
//! This module builds the second index once per waveform bank: every reference
//! line is decoded from the DCT bank, streamed through one `Extractor`, and the
//! resulting `(hash → [(track, anchor)])` map is cached next to the bank so the
//! next load skips the work.

use std::collections::{HashMap, HashSet};
use std::fs::File;
#[cfg(test)]
use std::io::Seek;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::UNIX_EPOCH;

use crate::stream_extract::{
    Extractor, Fingerprint, FANOUT, HOP, MAX_PAIR, MIN_PAIR, PEAK_COUNT, RATE,
};

/// Bumped whenever the extractor's coordinates change, so a stale cache from an
/// older build is rebuilt instead of silently voting in another geometry.
const MAGIC: &[u8; 8] = b"HCSIDX02";

/// Identity of the bank a cache was built from: size plus modification time.
/// Cheaper than hashing a multi-megabyte file, and a rebuilt bank changes both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    bytes: u64,
    seconds: u64,
    nanos: u32,
}

impl Stamp {
    #[cfg(test)]
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            bytes: meta.len(),
            seconds: modified.as_secs(),
            nanos: modified.subsec_nanos(),
        })
    }
}

#[derive(Default)]
pub struct StreamIndex {
    rows: HashMap<u32, Vec<(i64, i64)>>,
    tracks: usize,
}

impl StreamIndex {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Run one reference line through the extractor and keep its coordinates.
    ///
    /// Each line gets a fresh `Extractor`: the frame clock starts at zero for
    /// every reference, which is exactly what the votes compare against.
    #[cfg(test)]
    pub fn add(&mut self, track: i64, samples: &[f32]) {
        let mut extractor = Extractor::new();
        let mut prints: Vec<Fingerprint> = Vec::new();
        extractor.push(samples, |print| prints.push(print));
        for print in prints {
            self.rows
                .entry(print.hash)
                .or_default()
                .push((track, print.anchor));
        }
        self.tracks += 1;
    }

    pub fn lookup(&self, hash: u32, output: &mut Vec<(i64, i64)>) {
        output.clear();
        if let Some(rows) = self.rows.get(&hash) {
            output.extend_from_slice(rows);
        }
    }

    pub fn tracks(&self) -> usize {
        self.tracks
    }

    pub fn rows(&self) -> usize {
        self.rows.values().map(Vec::len).sum()
    }

    #[cfg(test)]
    pub fn hashes(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub fn save(&self, path: &Path, stamp: Stamp) -> std::io::Result<()> {
        let temporary = path.with_extension("bin.tmp");
        {
            let mut writer = BufWriter::new(File::create(&temporary)?);
            writer.write_all(MAGIC)?;
            writer.write_all(&stamp.bytes.to_le_bytes())?;
            writer.write_all(&stamp.seconds.to_le_bytes())?;
            writer.write_all(&stamp.nanos.to_le_bytes())?;
            writer.write_all(&(self.tracks as u64).to_le_bytes())?;
            writer.write_all(&(self.rows.len() as u64).to_le_bytes())?;
            // Hash order is irrelevant to lookups; sorting keeps the file (and
            // therefore the build) reproducible from the same input.
            let mut hashes: Vec<&u32> = self.rows.keys().collect();
            hashes.sort_unstable();
            for hash in hashes {
                let rows = &self.rows[hash];
                writer.write_all(&hash.to_le_bytes())?;
                writer.write_all(&(rows.len() as u32).to_le_bytes())?;
                for (track, anchor) in rows {
                    writer.write_all(&track.to_le_bytes())?;
                    writer.write_all(&(*anchor as i32).to_le_bytes())?;
                }
            }
            writer.flush()?;
        }
        std::fs::rename(&temporary, path)
    }

    /// Load a cache only if it was built from this exact bank and extractor.
    pub fn load(path: &Path, stamp: Stamp) -> Option<Self> {
        let mut reader = BufReader::new(File::open(path).ok()?);
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic).ok()?;
        if &magic != MAGIC {
            return None;
        }
        if read_u64(&mut reader)? != stamp.bytes
            || read_u64(&mut reader)? != stamp.seconds
            || read_u32(&mut reader)? != stamp.nanos
        {
            return None;
        }
        let tracks = read_u64(&mut reader)? as usize;
        let count = read_u64(&mut reader)? as usize;
        let mut rows: HashMap<u32, Vec<(i64, i64)>> = HashMap::with_capacity(count);
        for _ in 0..count {
            let hash = read_u32(&mut reader)?;
            let len = read_u32(&mut reader)? as usize;
            let mut entries = Vec::with_capacity(len);
            for _ in 0..len {
                let track = read_i64(&mut reader)?;
                let anchor = i64::from(read_u32(&mut reader)? as i32);
                entries.push((track, anchor));
            }
            rows.insert(hash, entries);
        }
        Some(Self { rows, tracks })
    }
}

// ---------------------------------------------------------------------------
// Packed form
//
// A real police bank holds ~1.1 M reference lines and ~575 M rows, so the
// `HashMap` above would need tens of gigabytes of resident memory. The packed
// layout copies upstream's compact index (`native/stream/stream_index.hpp`,
// `GSSTRM03`): a fixed directory of `(first, count)` per hash plus one `u32`
// per row holding `(track << anchor_bits) | anchor`. Lookups touch two cache
// lines; the whole file is memory-mapped and never loaded.
// ---------------------------------------------------------------------------

/// Bumped when the packing changes; the extractor version is already covered by
/// `MAGIC`, which the packed magic repeats in its own file for the peeker.
const PACKED_MAGIC: &[u8; 8] = b"HCSIDX03";
const PACKED_VERSION: u32 = 3;
const HEADER_BYTES: usize = 88;
/// `first` (u32) plus `count` (u32) per hash. `stream_extract` packs a hash as
/// `(f1 << 16) | (f2 << 8) | dt` with peaks in 9..=184, so the space is 2^24 —
/// not the 2^20 of the windowed postings table in `compact`.
const HASH_SPACE: usize = 1 << 24;
const DIRECTORY_ENTRY: usize = 8;
/// 256 build files of 2^16 hashes each, so one bucket sorts in a few tens of
/// megabytes and the buckets are already in hash order.
const BUCKETS: usize = 256;
const BUCKET_SHIFT: u32 = 16;

/// Read-only view of a packed index file.
pub struct PackedIndex {
    map: memmap2::Mmap,
    anchor_bits: u32,
    tracks: usize,
    rows: usize,
    tracks_offset: usize,
    directory_offset: usize,
    postings_offset: usize,
}

impl PackedIndex {
    pub fn open(path: &Path, stamp: Stamp) -> Option<Self> {
        let file = File::open(path).ok()?;
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        if map.len() < HEADER_BYTES || &map[..8] != PACKED_MAGIC {
            return None;
        }
        let word = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(map.get(at..at + 4)?.try_into().ok()?))
        };
        let wide = |at: usize| -> Option<u64> {
            Some(u64::from_le_bytes(map.get(at..at + 8)?.try_into().ok()?))
        };
        if word(8)? != PACKED_VERSION {
            return None;
        }
        if wide(64)? != stamp.bytes || wide(72)? != stamp.seconds || word(80)? != stamp.nanos {
            return None;
        }
        let anchor_bits = word(20)?;
        if !(1..=31).contains(&anchor_bits) {
            return None;
        }
        let tracks = wide(24)? as usize;
        let rows = wide(32)? as usize;
        let tracks_offset = wide(40)? as usize;
        let directory_offset = wide(48)? as usize;
        let postings_offset = wide(56)? as usize;
        if tracks_offset != HEADER_BYTES
            || directory_offset != tracks_offset + 8 * tracks
            || postings_offset != directory_offset + DIRECTORY_ENTRY * HASH_SPACE
            || postings_offset + 4 * rows > map.len()
        {
            return None;
        }
        Some(Self {
            map,
            anchor_bits,
            tracks,
            rows,
            tracks_offset,
            directory_offset,
            postings_offset,
        })
    }

    pub fn tracks(&self) -> usize {
        self.tracks
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    fn track(&self, index: u32) -> i64 {
        let at = self.tracks_offset + index as usize * 8;
        i64::from_le_bytes(self.map[at..at + 8].try_into().unwrap())
    }

    pub fn lookup(&self, hash: u32, output: &mut Vec<(i64, i64)>) {
        output.clear();
        if (hash as usize) >= HASH_SPACE {
            return;
        }
        let entry = self.directory_offset + hash as usize * DIRECTORY_ENTRY;
        let first = u32::from_le_bytes(self.map[entry..entry + 4].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(self.map[entry + 4..entry + 8].try_into().unwrap()) as usize;
        let mask = (1u64 << self.anchor_bits) - 1;
        for row in first..first + count {
            let at = self.postings_offset + row * 4;
            let packed = u64::from(u32::from_le_bytes(self.map[at..at + 4].try_into().unwrap()));
            output.push((
                self.track((packed >> self.anchor_bits) as u32),
                (packed & mask) as i64,
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Upstream GameSub stream index (`GSSTRM03` / legacy `GSSTRM02`)
//
// The extractor constants and hash geometry are identical to upstream
// (`native/stream/stream.cpp`), so an index built by upstream's
// `build_stream_police.py` can be memory-mapped directly. The catalog stores
// string track ids per library; the bindings JSON next to the file pins them to
// a resource revision, matching upstream's `stream_provider.py` checks.
// ---------------------------------------------------------------------------

const UPSTREAM_MAGIC: &[u8; 8] = b"GSSTRM03";
const UPSTREAM_LEGACY_MAGIC: &[u8; 8] = b"GSSTRM02";
const UPSTREAM_HEADER: usize = 64;
const UPSTREAM_LAYOUT: usize = 16;

pub fn bindings_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bindings.json");
    PathBuf::from(name)
}

/// What the library knows about the pack an upstream index should belong to.
pub struct UpstreamContext<'a> {
    pub resource_id: Option<&'a str>,
    pub audio_revision: Option<&'a str>,
    /// Catalog track id to local track row. The library fills it with raw
    /// database ids first, then unified source identities, then canonical ids.
    pub aliases: &'a HashMap<&'a str, i64>,
    /// Number of local tracks this index must cover; zero skips the check.
    pub expected_tracks: usize,
}

/// Whether the file at `path` starts with an upstream GSSTRM02/03 magic.
pub fn is_upstream(path: &Path) -> bool {
    let mut head = [0u8; 8];
    File::open(path)
        .ok()
        .and_then(|mut file| file.read_exact(&mut head).ok())
        .is_some_and(|_| &head == UPSTREAM_MAGIC || &head == UPSTREAM_LEGACY_MAGIC)
}

pub struct UpstreamIndex {
    map: memmap2::Mmap,
    tracks: usize,
    rows: u64,
    layout: UpstreamLayout,
}

enum UpstreamLayout {
    Compact {
        anchor_bits: u32,
        library: u32,
        mapped: Vec<Option<i64>>,
        bucket_count: usize,
        buckets_offset: usize,
        postings_offset: usize,
    },
    Legacy {
        library: u32,
        mapped: Vec<Option<i64>>,
        records_offset: usize,
    },
}

fn slice_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn slice_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

struct CatalogReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> CatalogReader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let value = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(value)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        if len > 16_384 {
            return None;
        }
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

impl UpstreamIndex {
    pub fn open(path: &Path, context: &UpstreamContext<'_>) -> Option<Self> {
        let file = File::open(path).ok()?;
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        let bytes: &[u8] = &map;
        if bytes.len() < UPSTREAM_HEADER {
            return None;
        }
        let compact = bytes.get(..8)? == UPSTREAM_MAGIC;
        let legacy = bytes.get(..8)? == UPSTREAM_LEGACY_MAGIC;
        if !compact && !legacy {
            return None;
        }
        if slice_u32(&bytes, 8)? != if compact { 3 } else { 2 } {
            return None;
        }
        if slice_u32(&bytes, 12)? != RATE
            || slice_u32(&bytes, 16)? != 512
            || slice_u32(&bytes, 20)? != HOP as u32
            || slice_u32(&bytes, 24)? != PEAK_COUNT as u32
            || slice_u32(&bytes, 28)? != MIN_PAIR as u32
            || slice_u32(&bytes, 32)? != MAX_PAIR as u32
            || slice_u32(&bytes, 36)? != FANOUT as u32
        {
            return None;
        }
        let libraries = slice_u32(&bytes, 40)? as usize;
        let track_count = slice_u32(&bytes, 44)? as usize;
        let rows = slice_u64(&bytes, 48)?;
        let records_offset = usize::try_from(slice_u64(&bytes, 56)?).ok()?;
        if !(1..=8).contains(&libraries) || track_count > 8_000_000 || records_offset % 8 != 0 {
            return None;
        }
        let catalog_start = if compact {
            UPSTREAM_HEADER + UPSTREAM_LAYOUT
        } else {
            UPSTREAM_HEADER
        };
        if records_offset < catalog_start || records_offset > bytes.len() {
            return None;
        }
        let (anchor_bits, bucket_count, buckets_offset, postings_offset) = if compact {
            if bytes.len() < catalog_start {
                return None;
            }
            let anchor_bits = slice_u32(&bytes, 64)?;
            let bucket_count = slice_u32(&bytes, 68)? as usize;
            let postings_offset = usize::try_from(slice_u64(&bytes, 72)?).ok()?;
            if !(1..=31).contains(&anchor_bits)
                || (track_count as u64) > (1u64 << (32 - anchor_bits))
                || rows > u64::from(u32::MAX)
                || postings_offset % 8 != 0
                || postings_offset < records_offset
            {
                return None;
            }
            let bucket_bytes = bucket_count.checked_add(1)?.checked_mul(8)?;
            if postings_offset != records_offset.checked_add(bucket_bytes)? {
                return None;
            }
            let postings_bytes = usize::try_from(rows.checked_mul(4)?).ok()?;
            if postings_offset.checked_add(postings_bytes)? != bytes.len() {
                return None;
            }
            (
                anchor_bits,
                bucket_count,
                records_offset,
                Some(postings_offset),
            )
        } else {
            let records_bytes = usize::try_from(rows.checked_mul(16)?).ok()?;
            if records_offset.checked_add(records_bytes)? != bytes.len() {
                return None;
            }
            (0, 0, records_offset, None)
        };
        // Bindings verify that the immutable index belongs to this resource
        // revision, equivalent to upstream's `.bindings.json` check.
        if context.resource_id.is_some() || context.audio_revision.is_some() {
            let raw = std::fs::read(bindings_path(path)).ok()?;
            let bindings: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            let object = bindings.as_object()?;
            if let Some(coverage) = object.get("_coverage") {
                if coverage.get("kind").and_then(serde_json::Value::as_str) != Some("full") {
                    return None;
                }
            }
            if let Some(resource) = context.resource_id {
                let expected = context.audio_revision?;
                if object.get(resource).and_then(serde_json::Value::as_str) != Some(expected) {
                    return None;
                }
            }
        }
        let mut catalog = CatalogReader {
            bytes: &bytes[catalog_start..records_offset],
            at: 0,
        };
        let mut library_names = Vec::with_capacity(libraries);
        for _ in 0..libraries {
            library_names.push(catalog.string()?);
        }
        let selected_library = match context.resource_id {
            Some(resource) => library_names.iter().position(|name| name == resource)?,
            None if libraries == 1 => 0,
            _ => return None,
        };
        let aliases = context.aliases;
        let mut mapped = vec![None; track_count];
        let mut covered = HashSet::new();
        for index in 0..track_count {
            let library = catalog.u32()? as usize;
            let samples = catalog.u64()?;
            let id = catalog.string()?;
            if library >= libraries {
                return None;
            }
            if compact && samples / HOP as u64 >= (1u64 << anchor_bits) {
                return None;
            }
            if library == selected_library {
                let track = *aliases.get(id.as_str())?;
                mapped[index] = Some(track);
                covered.insert(track);
            }
        }
        if context.expected_tracks != 0 && covered.len() != context.expected_tracks {
            return None;
        }
        let layout = if let Some(postings_offset) = postings_offset {
            // Validate the compact bucket table, including its sentinel.
            let bucket_key =
                |index: usize| slice_u32(&bytes, buckets_offset + index * 8).unwrap_or(0);
            let bucket_first =
                |index: usize| slice_u32(&bytes, buckets_offset + index * 8 + 4).unwrap_or(0);
            if bucket_key(bucket_count) != u32::MAX || u64::from(bucket_first(bucket_count)) != rows
            {
                return None;
            }
            if bucket_count > 0 && bucket_first(0) != 0 {
                return None;
            }
            for index in 0..bucket_count {
                let key = bucket_key(index);
                let next_key = bucket_key(index + 1);
                let first = bucket_first(index);
                let next_first = bucket_first(index + 1);
                if key >= next_key
                    || first >= next_first
                    || u64::from(next_first) > rows
                    || (key & 7) as usize >= libraries
                    || (key >> 3) >= 1 << 24
                {
                    return None;
                }
            }
            UpstreamLayout::Compact {
                anchor_bits,
                library: selected_library as u32,
                mapped,
                bucket_count,
                buckets_offset,
                postings_offset,
            }
        } else {
            UpstreamLayout::Legacy {
                library: selected_library as u32,
                mapped,
                records_offset,
            }
        };
        Some(Self {
            map,
            tracks: track_count,
            rows,
            layout,
        })
    }

    pub fn tracks(&self) -> usize {
        self.tracks
    }

    pub fn rows(&self) -> usize {
        usize::try_from(self.rows).unwrap_or(usize::MAX)
    }

    pub fn lookup(&self, hash: u32, output: &mut Vec<(i64, i64)>) {
        output.clear();
        if hash >= 1 << 24 {
            return;
        }
        match &self.layout {
            UpstreamLayout::Compact {
                anchor_bits,
                library,
                mapped,
                bucket_count,
                buckets_offset,
                postings_offset,
            } => {
                let key = (hash << 3) | *library;
                let bucket_key = |index: usize| -> u32 {
                    slice_u32(&self.map, *buckets_offset + index * 8).unwrap_or(u32::MAX)
                };
                let bucket_first = |index: usize| -> u32 {
                    slice_u32(&self.map, *buckets_offset + index * 8 + 4).unwrap_or(u32::MAX)
                };
                let mut low = 0usize;
                let mut high = *bucket_count;
                while low < high {
                    let middle = low + (high - low) / 2;
                    if bucket_key(middle) < key {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                if low >= *bucket_count || bucket_key(low) != key {
                    return;
                }
                let first = bucket_first(low) as usize;
                let end = bucket_first(low + 1) as usize;
                let bits = *anchor_bits;
                let mask = (1u64 << bits) - 1;
                for row in first..end {
                    let packed =
                        u64::from(slice_u32(&self.map, *postings_offset + row * 4).unwrap_or(0));
                    let track = (packed >> bits) as usize;
                    let anchor = (packed & mask) as i64;
                    if let Some(Some(local)) = mapped.get(track) {
                        output.push((*local, anchor));
                    }
                }
            }
            UpstreamLayout::Legacy {
                library,
                mapped,
                records_offset,
            } => {
                let record = |index: usize| -> (u32, u32, u32, i64) {
                    let at = *records_offset + index * 16;
                    (
                        slice_u32(&self.map, at).unwrap_or(u32::MAX),
                        slice_u32(&self.map, at + 4).unwrap_or(u32::MAX),
                        slice_u32(&self.map, at + 8).unwrap_or(u32::MAX),
                        i64::from(slice_u32(&self.map, at + 12).unwrap_or(0) as i32),
                    )
                };
                let count = self.rows();
                let target = (hash, *library);
                let mut low = 0usize;
                let mut high = count;
                while low < high {
                    let middle = low + (high - low) / 2;
                    let row = record(middle);
                    if (row.0, row.1) < target {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                while low < count {
                    let row = record(low);
                    if (row.0, row.1) != target {
                        break;
                    }
                    if row.3 >= 0 {
                        if let Some(Some(local)) = mapped.get(row.2 as usize) {
                            output.push((*local, row.3));
                        }
                    }
                    low += 1;
                }
            }
        }
    }
}

/// Either form of the index: small fixtures keep the map, real packs the file.
pub enum References {
    Memory(StreamIndex),
    Packed(PackedIndex),
    Upstream(UpstreamIndex),
}

impl References {
    /// Dispatch on the magic so one call site accepts all layouts. The legacy
    /// local formats are stamped by the pack database; upstream `GSSTRM03`
    /// files are validated by resource/revision bindings instead.
    #[cfg(test)]
    pub fn open(path: &Path, stamp: Stamp) -> Option<Self> {
        Self::open_any(path, Some(stamp), None)
    }

    pub fn open_any(
        path: &Path,
        stamp: Option<Stamp>,
        upstream: Option<&UpstreamContext<'_>>,
    ) -> Option<Self> {
        let mut head = [0u8; 8];
        File::open(path).ok()?.read_exact(&mut head).ok()?;
        if &head == PACKED_MAGIC {
            return PackedIndex::open(path, stamp?).map(Self::Packed);
        }
        if &head == MAGIC {
            return StreamIndex::load(path, stamp?).map(Self::Memory);
        }
        if &head == UPSTREAM_MAGIC || &head == UPSTREAM_LEGACY_MAGIC {
            return UpstreamIndex::open(path, upstream?).map(Self::Upstream);
        }
        None
    }

    pub fn lookup(&self, hash: u32, output: &mut Vec<(i64, i64)>) {
        match self {
            Self::Memory(index) => index.lookup(hash, output),
            Self::Packed(index) => index.lookup(hash, output),
            Self::Upstream(index) => index.lookup(hash, output),
        }
    }

    pub fn tracks(&self) -> usize {
        match self {
            Self::Memory(index) => index.tracks(),
            Self::Packed(index) => index.tracks(),
            Self::Upstream(index) => index.tracks(),
        }
    }

    pub fn rows(&self) -> usize {
        match self {
            Self::Memory(index) => index.rows(),
            Self::Packed(index) => index.rows(),
            Self::Upstream(index) => index.rows(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PackedStats {
    pub tracks: usize,
    pub rows: u64,
    pub bytes: u64,
    pub anchor_bits: u32,
}

/// Streaming builder: rows go to 256 hash-partitioned files, then each file is
/// sorted and written out in hash order, so the finished postings need no
/// second sort and only one bucket is ever resident.
#[cfg(test)]
pub struct PackedWriter {
    directory: std::path::PathBuf,
    buckets: Vec<BufWriter<File>>,
    tracks: Vec<i64>,
    frames: u32,
    rows: u64,
    failure: Option<String>,
}

#[cfg(test)]
impl PackedWriter {
    pub fn new(directory: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let mut buckets = Vec::with_capacity(BUCKETS);
        for bucket in 0..BUCKETS {
            buckets.push(BufWriter::new(File::create(
                directory.join(format!("bucket-{bucket:03}")),
            )?));
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            buckets,
            tracks: Vec::new(),
            frames: 0,
            rows: 0,
            failure: None,
        })
    }

    /// One reference line. Kept infallible so pack builders in the test fixture
    /// path read like `StreamIndex::add`; the first write error is remembered
    /// and surfaces from `finish`.
    pub fn add(&mut self, track: i64, samples: &[f32]) {
        let index = self.tracks.len() as u32;
        self.tracks.push(track);
        self.frames = self.frames.max((samples.len() / HOP).max(1) as u32);
        let mut extractor = Extractor::new();
        let mut prints: Vec<Fingerprint> = Vec::new();
        extractor.push(samples, |print| prints.push(print));
        self.rows += prints.len() as u64;
        for print in prints {
            let hash = print.hash;
            let mut record = [0u8; 12];
            record[..4].copy_from_slice(&hash.to_le_bytes());
            record[4..8].copy_from_slice(&index.to_le_bytes());
            record[8..].copy_from_slice(&(print.anchor.max(0) as u32).to_le_bytes());
            let bucket = (hash >> BUCKET_SHIFT) as usize;
            let written = self.buckets[bucket].write_all(&record);
            self.fail_on(written);
        }
    }

    fn fail_on(&mut self, result: std::io::Result<()>) {
        if let Err(error) = result {
            self.failure.get_or_insert_with(|| error.to_string());
        }
    }

    pub fn finish(mut self, path: &Path, stamp: Stamp) -> std::io::Result<PackedStats> {
        for bucket in &mut self.buckets {
            bucket.flush()?;
        }
        self.buckets.clear();
        if let Some(message) = &self.failure {
            return Err(std::io::Error::other(message.clone()));
        }
        let tracks = self.tracks.len();
        let mut anchor_bits = 1u32;
        while (1u64 << anchor_bits) < u64::from(self.frames.max(1)) {
            anchor_bits += 1;
        }
        if tracks as u64 > 1u64 << (32 - anchor_bits) {
            return Err(std::io::Error::other(format!(
                "packed index cannot address {tracks} tracks with {anchor_bits} anchor bits"
            )));
        }
        let tracks_offset = HEADER_BYTES;
        let directory_offset = tracks_offset + 8 * tracks;
        let postings_offset = directory_offset + DIRECTORY_ENTRY * HASH_SPACE;
        let temporary = path.with_extension("bin.tmp");
        let mut cursor = 0u64;
        {
            let mut out = BufWriter::new(File::create(&temporary)?);
            out.write_all(&vec![0u8; HEADER_BYTES])?;
            for track in &self.tracks {
                out.write_all(&track.to_le_bytes())?;
            }
            out.write_all(&vec![0u8; DIRECTORY_ENTRY * HASH_SPACE])?;
            let mut firsts = vec![0u32; HASH_SPACE];
            let mut counts = vec![0u32; HASH_SPACE];
            for bucket in 0..BUCKETS {
                let records = read_records(&self.directory.join(format!("bucket-{bucket:03}")))?;
                for (hash, track, anchor) in records {
                    let slot = hash as usize;
                    if counts[slot] == 0 {
                        firsts[slot] = u32::try_from(cursor)
                            .map_err(|_| std::io::Error::other("more than 4 G rows"))?;
                    }
                    counts[slot] += 1;
                    let packed = (track << anchor_bits) | anchor;
                    out.write_all(&packed.to_le_bytes())?;
                    cursor += 1;
                }
            }
            out.seek(std::io::SeekFrom::Start(directory_offset as u64))?;
            for hash in 0..HASH_SPACE {
                out.write_all(&firsts[hash].to_le_bytes())?;
                out.write_all(&counts[hash].to_le_bytes())?;
            }
            out.seek(std::io::SeekFrom::Start(0))?;
            out.write_all(PACKED_MAGIC)?;
            out.write_all(&PACKED_VERSION.to_le_bytes())?;
            out.write_all(&(crate::stream_extract::RATE as u32).to_le_bytes())?;
            out.write_all(&(HOP as u32).to_le_bytes())?;
            out.write_all(&anchor_bits.to_le_bytes())?;
            out.write_all(&(tracks as u64).to_le_bytes())?;
            out.write_all(&cursor.to_le_bytes())?;
            out.write_all(&(tracks_offset as u64).to_le_bytes())?;
            out.write_all(&(directory_offset as u64).to_le_bytes())?;
            out.write_all(&(postings_offset as u64).to_le_bytes())?;
            out.write_all(&stamp.bytes.to_le_bytes())?;
            out.write_all(&stamp.seconds.to_le_bytes())?;
            out.write_all(&stamp.nanos.to_le_bytes())?;
            out.write_all(&0u32.to_le_bytes())?;
            out.flush()?;
        }
        std::fs::rename(&temporary, path)?;
        let _ = std::fs::remove_dir_all(&self.directory);
        Ok(PackedStats {
            tracks,
            rows: cursor,
            bytes: std::fs::metadata(path)?.len(),
            anchor_bits,
        })
    }
}

/// Read one bucket and hand back its records sorted by `(hash, track, anchor)`.
fn read_records(path: &Path) -> std::io::Result<Vec<(u32, u32, u32)>> {
    let mut bytes = std::fs::read(path)?;
    if bytes.len() % 12 != 0 {
        return Err(std::io::Error::other("truncated bucket"));
    }
    let mut records = Vec::with_capacity(bytes.len() / 12);
    let mut at = 0;
    while at + 12 <= bytes.len() {
        let hash = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let track = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
        let anchor = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap());
        records.push((hash, track, anchor));
        at += 12;
    }
    bytes.clear();
    records.sort_unstable();
    Ok(records)
}

/// Writes the upstream `GSSTRM03` layout directly from decoded reference PCM.
/// One library per file; rows are partitioned into the same 256 hash buckets as
/// `PackedWriter`, sorted, deduplicated, then packed into the sparse bucket
/// table plus `u32` postings.
pub struct UpstreamWriter {
    directory: PathBuf,
    buckets: Vec<BufWriter<File>>,
    library: String,
    tracks: Vec<(String, u64)>,
    ids: HashSet<String>,
    frames: u32,
    records: u64,
    failure: Option<String>,
}

impl UpstreamWriter {
    pub fn new(directory: &Path, library: &str) -> std::io::Result<Self> {
        if library.is_empty() || library.len() > 16_384 {
            return Err(std::io::Error::other("invalid stream library name"));
        }
        std::fs::create_dir_all(directory)?;
        let mut buckets = Vec::with_capacity(BUCKETS);
        for bucket in 0..BUCKETS {
            buckets.push(BufWriter::new(File::create(
                directory.join(format!("bucket-{bucket:03}")),
            )?));
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            buckets,
            library: library.to_owned(),
            tracks: Vec::new(),
            ids: HashSet::new(),
            frames: 0,
            records: 0,
            failure: None,
        })
    }

    pub fn has_records(&self) -> bool {
        self.records > 0
    }

    pub fn add(&mut self, id: &str, samples: &[f32]) {
        if self.failure.is_some() {
            return;
        }
        if id.is_empty() || id.len() > 16_384 {
            self.failure = Some("invalid or empty stream track id".into());
            return;
        }
        if self.tracks.len() >= 8_000_000 {
            self.failure = Some("too many reference tracks".into());
            return;
        }
        if !self.ids.insert(id.to_owned()) {
            self.failure = Some(format!("duplicate stream track id: {id}"));
            return;
        }
        if samples.len() as u64 > i64::from(i32::MAX) as u64 * HOP as u64 {
            self.failure = Some("reference line is too long".into());
            return;
        }
        let index = self.tracks.len() as u32;
        self.tracks.push((id.to_owned(), samples.len() as u64));
        self.frames = self.frames.max((samples.len() / HOP).max(1) as u32);
        let mut extractor = Extractor::new();
        let mut prints: Vec<Fingerprint> = Vec::new();
        extractor.push(samples, |print| prints.push(print));
        for print in prints {
            if print.hash >= 1 << 24 || print.anchor < 0 || print.anchor > i64::from(u32::MAX) {
                self.failure = Some("fingerprint outside stream index range".into());
                return;
            }
            let mut record = [0u8; 12];
            record[..4].copy_from_slice(&print.hash.to_le_bytes());
            record[4..8].copy_from_slice(&index.to_le_bytes());
            record[8..].copy_from_slice(&(print.anchor as u32).to_le_bytes());
            let bucket = (print.hash >> BUCKET_SHIFT) as usize;
            if let Err(error) = self.buckets[bucket].write_all(&record) {
                self.failure = Some(error.to_string());
                return;
            }
            self.records += 1;
        }
    }

    pub fn finish(mut self, path: &Path) -> std::io::Result<PackedStats> {
        for bucket in &mut self.buckets {
            bucket.flush()?;
        }
        self.buckets.clear();
        if let Some(message) = &self.failure {
            return Err(std::io::Error::other(message.clone()));
        }
        if self.tracks.is_empty() {
            return Err(std::io::Error::other("empty stream index"));
        }
        let tracks = self.tracks.len();
        let mut anchor_bits = 1u32;
        while (1u64 << anchor_bits) <= u64::from(self.frames.max(1)) {
            anchor_bits += 1;
        }
        if anchor_bits > 31 || tracks as u64 > (1u64 << (32 - anchor_bits)) {
            return Err(std::io::Error::other(format!(
                "upstream index cannot address {tracks} tracks with {anchor_bits} anchor bits"
            )));
        }
        let mut catalog = Vec::new();
        let string = |out: &mut Vec<u8>, value: &str| {
            out.extend_from_slice(&(value.len() as u32).to_le_bytes());
            out.extend_from_slice(value.as_bytes());
        };
        string(&mut catalog, &self.library);
        for (id, samples) in &self.tracks {
            catalog.extend_from_slice(&0u32.to_le_bytes());
            catalog.extend_from_slice(&samples.to_le_bytes());
            string(&mut catalog, id);
        }
        while catalog.len() % 8 != 0 {
            catalog.push(0);
        }
        let records_offset = UPSTREAM_HEADER + UPSTREAM_LAYOUT + catalog.len();
        let postings_temp = self.directory.join("postings.bin");
        let mut buckets: Vec<(u32, u32)> = Vec::new();
        let mut cursor = 0u32;
        let mut previous: Option<(u32, u32, u32)> = None;
        {
            let mut postings = BufWriter::new(File::create(&postings_temp)?);
            for bucket in 0..BUCKETS {
                let records = read_records(&self.directory.join(format!("bucket-{bucket:03}")))?;
                for (hash, track, anchor) in records {
                    if previous == Some((hash, track, anchor)) {
                        continue;
                    }
                    previous = Some((hash, track, anchor));
                    if hash >= 1 << 24
                        || (track as u64) >= (1u64 << (32 - anchor_bits))
                        || anchor >= (1u32 << anchor_bits)
                    {
                        return Err(std::io::Error::other("record outside upstream index range"));
                    }
                    if u64::from(cursor) >= u64::from(u32::MAX) {
                        return Err(std::io::Error::other("more than 4 G rows"));
                    }
                    let key = hash << 3;
                    match buckets.last() {
                        Some(&(previous_key, _)) if previous_key == key => {}
                        Some(&(previous_key, _)) if key < previous_key => {
                            return Err(std::io::Error::other("records are not sorted by hash"));
                        }
                        _ => buckets.push((key, cursor)),
                    }
                    let packed = (track << anchor_bits) | anchor;
                    postings.write_all(&packed.to_le_bytes())?;
                    cursor += 1;
                }
            }
            postings.flush()?;
        }
        if buckets.is_empty() {
            return Err(std::io::Error::other("empty stream index"));
        }
        let bucket_count = u32::try_from(buckets.len())
            .map_err(|_| std::io::Error::other("too many stream buckets"))?;
        buckets.push((u32::MAX, cursor));
        let postings_offset = records_offset + buckets.len() * 8;
        let expected = postings_offset as u64 + 4 * u64::from(cursor);
        let temporary = path.with_extension("bin.tmp");
        {
            let mut out = BufWriter::new(File::create(&temporary)?);
            out.write_all(UPSTREAM_MAGIC)?;
            out.write_all(&3u32.to_le_bytes())?;
            out.write_all(&RATE.to_le_bytes())?;
            out.write_all(&512u32.to_le_bytes())?;
            out.write_all(&(HOP as u32).to_le_bytes())?;
            out.write_all(&(PEAK_COUNT as u32).to_le_bytes())?;
            out.write_all(&(MIN_PAIR as u32).to_le_bytes())?;
            out.write_all(&(MAX_PAIR as u32).to_le_bytes())?;
            out.write_all(&(FANOUT as u32).to_le_bytes())?;
            out.write_all(&1u32.to_le_bytes())?;
            out.write_all(&(tracks as u32).to_le_bytes())?;
            out.write_all(&u64::from(cursor).to_le_bytes())?;
            out.write_all(&(records_offset as u64).to_le_bytes())?;
            out.write_all(&anchor_bits.to_le_bytes())?;
            out.write_all(&bucket_count.to_le_bytes())?;
            out.write_all(&(postings_offset as u64).to_le_bytes())?;
            out.write_all(&catalog)?;
            for (key, first) in &buckets {
                out.write_all(&key.to_le_bytes())?;
                out.write_all(&first.to_le_bytes())?;
            }
            let mut postings = BufReader::new(File::open(&postings_temp)?);
            std::io::copy(&mut postings, &mut out)?;
            out.flush()?;
        }
        let bytes = std::fs::metadata(&temporary)?.len();
        if bytes != expected {
            return Err(std::io::Error::other("upstream index length mismatch"));
        }
        std::fs::rename(&temporary, path)?;
        let _ = std::fs::remove_file(&postings_temp);
        let _ = std::fs::remove_dir_all(&self.directory);
        Ok(PackedStats {
            tracks,
            rows: u64::from(cursor),
            bytes,
            anchor_bits,
        })
    }
}

fn read_u64(reader: &mut impl Read) -> Option<u64> {
    let mut buffer = [0u8; 8];
    reader.read_exact(&mut buffer).ok()?;
    Some(u64::from_le_bytes(buffer))
}

fn read_i64(reader: &mut impl Read) -> Option<i64> {
    let mut buffer = [0u8; 8];
    reader.read_exact(&mut buffer).ok()?;
    Some(i64::from_le_bytes(buffer))
}

fn read_u32(reader: &mut impl Read) -> Option<u32> {
    let mut buffer = [0u8; 4];
    reader.read_exact(&mut buffer).ok()?;
    Some(u32::from_le_bytes(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, seconds: f32) -> Vec<f32> {
        let rate = crate::stream_extract::RATE as f32;
        (0..(rate * seconds) as usize)
            .map(|index| (index as f32 / rate * hz * std::f32::consts::TAU).sin() * 0.4)
            .collect()
    }

    #[test]
    fn a_packed_index_answers_exactly_like_the_map() {
        let dir = std::env::temp_dir().join(format!("hearclear-packed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bank = dir.join("bank.packets.bin");
        std::fs::write(&bank, b"fake").unwrap();
        let stamp = Stamp::of(&bank).unwrap();

        let lines: [(i64, Vec<f32>); 3] = [
            (7, tone(440.0, 0.8)),
            (9, tone(1200.0, 0.8)),
            (11, tone(300.0, 0.6)),
        ];
        let mut memory = StreamIndex::new();
        let mut writer = PackedWriter::new(&dir.join("buckets")).unwrap();
        for (track, pcm) in &lines {
            memory.add(*track, pcm);
            writer.add(*track, pcm);
        }
        let packed_path = dir.join("packed.bin");
        let stats = writer.finish(&packed_path, stamp).unwrap();
        assert_eq!(stats.tracks, 3);
        assert_eq!(stats.rows, memory.rows() as u64);

        let packed = PackedIndex::open(&packed_path, stamp).expect("打包索引应当能打开");
        assert_eq!(packed.tracks(), 3);
        assert_eq!(packed.rows(), memory.rows());
        let mut from_map = Vec::new();
        let mut from_file = Vec::new();
        for hash in memory.rows.keys() {
            memory.lookup(*hash, &mut from_map);
            packed.lookup(*hash, &mut from_file);
            assert_eq!(from_map, from_file, "哈希 {hash} 的两种索引结果不同");
        }
        // The file is the one the library loads, so the dispatch has to pick it.
        match References::open(&packed_path, stamp) {
            Some(References::Packed(index)) => assert_eq!(index.rows(), memory.rows()),
            _ => panic!("References::open 没认出打包索引"),
        }

        // A rebuilt bank invalidates the packed file exactly like the map one.
        std::fs::write(&bank, b"fake and larger").unwrap();
        let other = Stamp::of(&bank).unwrap();
        assert!(PackedIndex::open(&packed_path, other).is_none());
        assert!(References::open(&packed_path, other).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_index_round_trips_and_misses_a_foreign_bank() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-stream-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bank = dir.join("bank.packets.bin");
        std::fs::write(&bank, b"fake").unwrap();
        let stamp = Stamp::of(&bank).unwrap();
        let cache = dir.join("bank.stream-index.bin");

        let mut index = StreamIndex::new();
        index.add(7, &tone(440.0, 0.6));
        index.add(9, &tone(1200.0, 0.6));
        assert!(index.hashes() > 0);
        index.save(&cache, stamp).unwrap();

        let loaded = StreamIndex::load(&cache, stamp).expect("缓存应当能读回");
        assert_eq!(loaded.tracks(), 2);
        assert_eq!(loaded.hashes(), index.hashes());
        let mut rows = Vec::new();
        for hash in index.rows.keys() {
            loaded.lookup(*hash, &mut rows);
            index.lookup(*hash, &mut rows.clone());
            assert!(!rows.is_empty(), "哈希 {hash} 在读回后消失了");
        }

        // A different bank size must invalidate the cache instead of voting in
        // coordinates the bank was not built from.
        std::fs::write(&bank, b"fake and larger").unwrap();
        let other = Stamp::of(&bank).unwrap();
        assert!(StreamIndex::load(&cache, other).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn compare_upstream(memory: &StreamIndex, loaded: &UpstreamIndex) {
        let mut from_map = Vec::new();
        let mut from_file = Vec::new();
        for hash in memory.rows.keys() {
            memory.lookup(*hash, &mut from_map);
            loaded.lookup(*hash, &mut from_file);
            from_map.sort_unstable();
            from_file.sort_unstable();
            assert_eq!(from_map, from_file, "hash {hash} differs");
        }
    }

    #[test]
    fn an_upstream_index_round_trips_and_checks_bindings() {
        let dir = std::env::temp_dir().join(format!("hearclear-upstream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lines: [(i64, &str, Vec<f32>); 3] = [
            (7, "audio_a", tone(440.0, 0.8)),
            (9, "audio_b", tone(1200.0, 0.8)),
            (11, "audio_c", tone(300.0, 0.6)),
        ];
        let mut memory = StreamIndex::new();
        let mut writer = UpstreamWriter::new(&dir.join("buckets"), "police_unified").unwrap();
        for (track, id, pcm) in &lines {
            memory.add(*track, pcm);
            writer.add(id, pcm);
        }
        let index_path = dir.join("stream-index.bin");
        let stats = writer.finish(&index_path).unwrap();
        assert_eq!(stats.tracks, 3);
        assert_eq!(stats.rows, memory.rows() as u64);
        let bytes = std::fs::read(&index_path).unwrap();
        assert_eq!(&bytes[..8], b"GSSTRM03");
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 3);
        std::fs::write(bindings_path(&index_path), br#"{"police_unified":"rev-1"}"#).unwrap();
        let aliases: HashMap<&str, i64> =
            lines.iter().map(|(track, id, _)| (*id, *track)).collect();
        let context = UpstreamContext {
            resource_id: Some("police_unified"),
            audio_revision: Some("rev-1"),
            aliases: &aliases,
            expected_tracks: 3,
        };
        let loaded = match References::open_any(&index_path, None, Some(&context)) {
            Some(References::Upstream(index)) => index,
            _ => panic!("GSSTRM03 index should open"),
        };
        assert_eq!(loaded.tracks(), 3);
        assert_eq!(loaded.rows(), memory.rows());
        compare_upstream(&memory, &loaded);

        let wrong_revision = UpstreamContext {
            resource_id: Some("police_unified"),
            audio_revision: Some("rev-2"),
            aliases: &aliases,
            expected_tracks: 3,
        };
        assert!(References::open_any(&index_path, None, Some(&wrong_revision)).is_none());
        let wrong_resource = UpstreamContext {
            resource_id: Some("music"),
            audio_revision: Some("rev-1"),
            aliases: &aliases,
            expected_tracks: 3,
        };
        assert!(References::open_any(&index_path, None, Some(&wrong_resource)).is_none());
        let partial: HashMap<&str, i64> = lines
            .iter()
            .take(2)
            .map(|(track, id, _)| (*id, *track))
            .collect();
        let partial_context = UpstreamContext {
            resource_id: Some("police_unified"),
            audio_revision: Some("rev-1"),
            aliases: &partial,
            expected_tracks: 2,
        };
        assert!(References::open_any(&index_path, None, Some(&partial_context)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_legacy_upstream(
        path: &Path,
        library: &str,
        lines: &[(i64, &str, Vec<f32>)],
        revision: &str,
    ) {
        let mut catalog = Vec::new();
        let string = |out: &mut Vec<u8>, value: &str| {
            out.extend_from_slice(&(value.len() as u32).to_le_bytes());
            out.extend_from_slice(value.as_bytes());
        };
        string(&mut catalog, library);
        for (_, id, pcm) in lines {
            catalog.extend_from_slice(&0u32.to_le_bytes());
            catalog.extend_from_slice(&(pcm.len() as u64).to_le_bytes());
            string(&mut catalog, id);
        }
        while catalog.len() % 8 != 0 {
            catalog.push(0);
        }
        let records_offset = UPSTREAM_HEADER + catalog.len();
        let mut records: Vec<(u32, u32, u32, i32)> = Vec::new();
        for (index, (_, _, pcm)) in lines.iter().enumerate() {
            let mut extractor = Extractor::new();
            extractor.push(pcm, |print| {
                records.push((print.hash, 0, index as u32, print.anchor as i32))
            });
        }
        records.sort_unstable();
        records.dedup();
        let mut file = Vec::new();
        file.extend_from_slice(UPSTREAM_LEGACY_MAGIC);
        file.extend_from_slice(&2u32.to_le_bytes());
        file.extend_from_slice(&RATE.to_le_bytes());
        file.extend_from_slice(&512u32.to_le_bytes());
        file.extend_from_slice(&(HOP as u32).to_le_bytes());
        file.extend_from_slice(&(PEAK_COUNT as u32).to_le_bytes());
        file.extend_from_slice(&(MIN_PAIR as u32).to_le_bytes());
        file.extend_from_slice(&(MAX_PAIR as u32).to_le_bytes());
        file.extend_from_slice(&(FANOUT as u32).to_le_bytes());
        file.extend_from_slice(&1u32.to_le_bytes());
        file.extend_from_slice(&(lines.len() as u32).to_le_bytes());
        file.extend_from_slice(&(records.len() as u64).to_le_bytes());
        file.extend_from_slice(&(records_offset as u64).to_le_bytes());
        assert_eq!(file.len(), UPSTREAM_HEADER);
        file.extend_from_slice(&catalog);
        for (hash, lib, track, anchor) in &records {
            file.extend_from_slice(&hash.to_le_bytes());
            file.extend_from_slice(&lib.to_le_bytes());
            file.extend_from_slice(&track.to_le_bytes());
            file.extend_from_slice(&anchor.to_le_bytes());
        }
        std::fs::write(path, file).unwrap();
        let mut bindings = serde_json::Map::new();
        bindings.insert(
            library.to_owned(),
            serde_json::Value::String(revision.to_owned()),
        );
        std::fs::write(
            bindings_path(path),
            serde_json::to_vec(&serde_json::Value::Object(bindings)).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_legacy_upstream_index_also_opens() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-upstream-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lines: [(i64, &str, Vec<f32>); 2] = [
            (3, "audio_x", tone(440.0, 0.7)),
            (5, "audio_y", tone(900.0, 0.7)),
        ];
        let mut memory = StreamIndex::new();
        for (track, _, pcm) in &lines {
            memory.add(*track, pcm);
        }
        let path = dir.join("stream-index.bin");
        write_legacy_upstream(&path, "police_target", &lines, "r1");
        let aliases: HashMap<&str, i64> =
            lines.iter().map(|(track, id, _)| (*id, *track)).collect();
        let context = UpstreamContext {
            resource_id: Some("police_target"),
            audio_revision: Some("r1"),
            aliases: &aliases,
            expected_tracks: 2,
        };
        let loaded = match References::open_any(&path, None, Some(&context)) {
            Some(References::Upstream(index)) => index,
            _ => panic!("GSSTRM02 index should open"),
        };
        assert_eq!(loaded.tracks(), 2);
        assert_eq!(loaded.rows(), memory.rows());
        compare_upstream(&memory, &loaded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_loads_an_upstream_index_and_maps_track_ids() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-upstream-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_fixture(&dir, 2, 1.0).unwrap();
        let first = tone(440.0, 0.8);
        let second = tone(880.0, 0.8);
        let mut writer =
            UpstreamWriter::new(&dir.join("stream-index.buckets"), "synthetic-fixture").unwrap();
        writer.add("fixture-00", &first);
        writer.add("fixture-01", &second);
        let index_path = dir.join("stream-index.bin");
        writer.finish(&index_path).unwrap();
        let mut bindings = serde_json::Map::new();
        bindings.insert(
            "synthetic-fixture".to_owned(),
            serde_json::Value::String("1".into()),
        );
        std::fs::write(
            bindings_path(&index_path),
            serde_json::to_vec(&serde_json::Value::Object(bindings)).unwrap(),
        )
        .unwrap();
        let library =
            crate::library::Library::open(&dir, "zh-Hans", crate::radio::Channel::Radio).unwrap();
        let mut rows: Vec<i64> = library.tracks.keys().copied().collect();
        rows.sort_unstable();
        assert_eq!(rows.len(), 2);
        let loaded = library
            .stream_index()
            .expect("the upstream index should be loaded");
        assert_eq!(loaded.tracks(), 2);
        let mut memory = StreamIndex::new();
        memory.add(rows[0], &first);
        memory.add(rows[1], &second);
        let mut from_map = Vec::new();
        let mut from_file = Vec::new();
        for hash in memory.rows.keys() {
            memory.lookup(*hash, &mut from_map);
            loaded.lookup(*hash, &mut from_file);
            from_map.sort_unstable();
            from_file.sort_unstable();
            assert_eq!(from_map, from_file, "hash {hash} differs");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Temporary measurement: hashes produced per second of reference audio on
    // the real police bank, so the pack-time index size can be projected.
    #[test]
    fn measure_upstream_bank() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let library =
            crate::library::Library::open(&root, "zh-Hans", crate::radio::Channel::Police)
                .expect("open pack");
        let total_tracks = library.tracks.len();
        let total_seconds: f64 = library.tracks.values().map(|info| info.duration).sum();
        let path = library.waveform_path.clone().expect("waveform bank");
        let (resource, revision, fingerprint) = library.waveform_binding().unwrap();
        let mut bank =
            crate::police_waveform::Bank::open(&path, &resource, &revision, &fingerprint)
                .expect("open bank");
        let mut ids: Vec<(i64, f64)> = library
            .tracks
            .iter()
            .filter(|(_, info)| info.duration > 1.0)
            .map(|(&track, info)| (track, info.duration))
            .collect();
        ids.sort_unstable_by_key(|&(track, _)| track);
        let mut seconds = 0.0f64;
        let mut rows = 0usize;
        let mut decoded = 0usize;
        let started = std::time::Instant::now();
        for &(track, duration) in ids.iter().take(200) {
            let Ok(Some(pcm)) = bank.reference(track, duration) else {
                continue;
            };
            decoded += 1;
            seconds += pcm.len() as f64 / crate::stream_extract::RATE as f64;
            let mut extractor = Extractor::new();
            let mut count = 0usize;
            extractor.push(&pcm, |_| count += 1);
            rows += count;
        }
        println!(
            "MEASURE decoded {decoded} tracks, {seconds:.1}s audio, {rows} rows, {:.1} rows/s, {:.1} ms/track, bank duration {total_seconds:.0}s over {total_tracks} tracks => projected rows {:.0}",
            rows as f64 / seconds,
            started.elapsed().as_millis() as f64 / decoded.max(1) as f64,
            rows as f64 / seconds * total_seconds
        );
    }
}
