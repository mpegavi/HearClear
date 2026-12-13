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

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::stream_extract::{Extractor, Fingerprint, HOP};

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
    pub fn new() -> Self {
        Self::default()
    }

    /// Run one reference line through the extractor and keep its coordinates.
    ///
    /// Each line gets a fresh `Extractor`: the frame clock starts at zero for
    /// every reference, which is exactly what the votes compare against.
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

/// Either form of the index: small fixtures keep the map, real packs the file.
pub enum References {
    Memory(StreamIndex),
    Packed(PackedIndex),
}

impl References {
    /// Dispatch on the magic so one call site accepts both layouts.
    pub fn open(path: &Path, stamp: Stamp) -> Option<Self> {
        let mut head = [0u8; 8];
        File::open(path).ok()?.read_exact(&mut head).ok()?;
        if &head == PACKED_MAGIC {
            return PackedIndex::open(path, stamp).map(Self::Packed);
        }
        if &head == MAGIC {
            return StreamIndex::load(path, stamp).map(Self::Memory);
        }
        None
    }

    pub fn lookup(&self, hash: u32, output: &mut Vec<(i64, i64)>) {
        match self {
            Self::Memory(index) => index.lookup(hash, output),
            Self::Packed(index) => index.lookup(hash, output),
        }
    }

    pub fn tracks(&self) -> usize {
        match self {
            Self::Memory(index) => index.tracks(),
            Self::Packed(index) => index.tracks(),
        }
    }

    pub fn rows(&self) -> usize {
        match self {
            Self::Memory(index) => index.rows(),
            Self::Packed(index) => index.rows(),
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
pub struct PackedWriter {
    directory: std::path::PathBuf,
    buckets: Vec<BufWriter<File>>,
    tracks: Vec<i64>,
    frames: u32,
    rows: u64,
    failure: Option<String>,
}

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
