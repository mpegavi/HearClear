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
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::stream_extract::{Extractor, Fingerprint};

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
}
