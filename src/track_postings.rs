//! Reader for the upstream per-track forward index (`track-postings`).
//!
//! Upstream ships three files next to each other (see
//! `reference/Veyra-LocalizationPlus-main/scripts/gamesub/python/gamesub/resource_files.py`
//! `TRACK_POSTING_FILES`, and `.../gamesub/compact_postings.py`
//! `reference_rows`):
//!
//! * `*.track-postings.index.json` — `{version, rows, track_slots, maximum_frame, …}`
//! * `*.track-postings.offsets.npy` — `<u4`, shape `(track_slots * pages + 1,)`,
//!   the cumulative row count per track (so `offsets[slot]..offsets[slot + 1]`
//!   are that track's rows in `packed`).
//! * `*.track-postings.packed.npy` — `<u4`, shape `(rows,)`, one row per entry.
//!
//! Each packed entry packs `(frame << 20) | hash`: the low 20 bits are the
//! 20-bit fingerprint hash, the high bits are the frame. The data was written
//! in `(frame, hash)` ascending order per track, so a page slice is already
//! ordered and a range query is two binary searches on the packed value.
//!
//! This module is deliberately **decoupled from `compact::Compact`**: it only
//! needs the three files above. The older `compact::TrackIndex` requires a
//! `Compact` candidate index (for the `metadata_sha256`/`source_rows` binding)
//! and is therefore unusable for a pack that ships the per-track index but no
//! global compact postings — which is exactly the "track index ignored" gap a
//! sqlite-backend police pack used to hit. When a `Compact` *is* present the
//! caller (`Library`) still cross-checks the two indices before trusting this
//! reader.
use crate::{compact::Npy, library::read_json, Result};
use serde::Deserialize;
use std::path::Path;

/// Frame bits of the per-track entry layout: `(frame << 20) | hash`.
const FRAME_SHIFT: u32 = 20;
const HASH_MASK: u32 = (1 << 20) - 1;
/// Frames covered by one offset slot (upstream `pages_per_track == maximum / 4096 + 1`).
const PAGE: i64 = 4096;

#[derive(Deserialize)]
struct TrackManifest {
    version: u32,
    rows: u64,
    track_slots: u32,
    pages_per_track: Option<u32>,
    maximum_frame: Option<u64>,
    #[serde(default)]
    metadata_sha256: Option<String>,
}

/// Memory-mapped, per-track forward index (upstream `track-postings`).
pub struct TrackPostings {
    version: u32,
    slots: u32,
    pages: u32,
    rows: u64,
    /// `slots * pages + 1` cumulative row offsets into `packed`.
    offsets: Vec<u32>,
    packed: Npy,
    metadata_sha256: Option<String>,
}

impl TrackPostings {
    /// Open the three files. `index` is the `*.track-postings.index.json`; the
    /// offsets and packed numpy arrays are opened read-only and memory-mapped.
    pub fn open(index: &Path, offsets_path: &Path, packed_path: &Path) -> Result<Self> {
        let manifest: TrackManifest = read_json(index)?;
        let pages = match manifest.version {
            1 => 1,
            2 => {
                let maximum = manifest
                    .maximum_frame
                    .ok_or("Missing track posting frame count")?;
                let pages = manifest
                    .pages_per_track
                    .ok_or("Missing track posting pages")?;
                if pages < 1 || u64::from(pages) != maximum / PAGE as u64 + 1 {
                    return Err("Bad track posting page layout".into());
                }
                pages
            }
            _ => return Err("Unsupported track posting version".into()),
        };
        let slots = u64::from(manifest.track_slots);
        let offset_count = slots * u64::from(pages) + 1;
        if offset_count > 50_000_000 {
            return Err("Track posting offset table is too large".into());
        }
        let offsets = Npy::open(offsets_path, &[4])?.read_all(offset_count as usize)?;
        if offsets.iter().any(|value| *value > u64::from(u32::MAX))
            || offsets.first() != Some(&0)
            || offsets.last() != Some(&manifest.rows)
            || offsets.windows(2).any(|pair| pair[1] < pair[0])
        {
            return Err("Incomplete track posting offsets".into());
        }
        let packed = Npy::open(packed_path, &[4])?;
        if packed.values() != manifest.rows {
            return Err("Incomplete track posting rows".into());
        }
        Ok(Self {
            version: manifest.version,
            slots: manifest.track_slots,
            pages,
            rows: manifest.rows,
            offsets: offsets.into_iter().map(|value| value as u32).collect(),
            packed,
            metadata_sha256: manifest.metadata_sha256,
        })
    }

    /// Number of tracks (`track_slots`). Empty tracks still occupy a slot.
    pub fn track_count(&self) -> u32 {
        self.slots
    }

    /// Total number of packed rows across all tracks.
    pub fn row_count(&self) -> u64 {
        self.rows
    }

    /// The `metadata_sha256` the index was built against, when it declares one.
    /// `Library` uses it to cross-check against the candidate index.
    pub fn metadata_sha256(&self) -> Option<&str> {
        self.metadata_sha256.as_deref()
    }

    /// Rows whose frame falls in the closed interval `[first, last]` for
    /// `track`, as `(hash, frame)` pairs. Mirrors upstream
    /// `compact_postings.py::reference_rows`: v1 is already `(frame, hash)`
    /// ascending so the slice is kept in place; v2 is re-sorted to
    /// `(hash, frame)` because upstream sorts that way there. Out-of-range
    /// tracks, empty tracks, and an inverted range all return an empty vector
    /// instead of panicking.
    pub fn rows(&mut self, track: i64, first: i64, last: i64) -> Result<Vec<(u32, i32)>> {
        let max_frame = i64::from(self.pages) * PAGE - 1;
        let first = first.clamp(0, max_frame);
        let last = last.clamp(0, max_frame);
        if track < 0 || track >= i64::from(self.slots) || last < first {
            return Ok(Vec::new());
        }
        let mut found: Vec<(u32, i32)> = Vec::new();
        let mut page = first / PAGE;
        while page <= last / PAGE {
            let slot = track as usize * self.pages as usize + page as usize;
            let start = u64::from(self.offsets[slot]);
            let end = u64::from(self.offsets[slot + 1]);
            let count = end.saturating_sub(start) as usize;
            if count > 0 {
                let values = self.packed.read_u32_range(start, count)?;
                let base = page * PAGE;
                let low = ((first - base).clamp(0, PAGE - 1) as u32) << FRAME_SHIFT;
                let high = (((last - base).clamp(0, PAGE - 1) as u32) << FRAME_SHIFT) | HASH_MASK;
                let from = values.partition_point(|value| *value < low);
                let to = values.partition_point(|value| *value <= high);
                for value in &values[from..to] {
                    found.push((
                        value & HASH_MASK,
                        ((value >> FRAME_SHIFT) as i64 + base) as i32,
                    ));
                }
            }
            page += 1;
        }
        if self.version >= 2 {
            found.sort_unstable_by_key(|&(hash, frame)| (hash, frame));
        }
        Ok(found)
    }

    /// Resolve the sibling `offsets`/`packed` paths for a `*.index.json` path,
    /// following upstream's naming (`<prefix>offsets.npy` / `<prefix>packed.npy`
    /// where `<prefix>` is the file name minus `index.json`).
    pub fn sibling_paths(index: &Path) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
        let name = index
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let prefix = name
            .strip_suffix("index.json")
            .filter(|prefix| prefix.ends_with('.') && !prefix.is_empty())
            .ok_or("Expected a *.index.json track posting file")?;
        Ok((
            index.with_file_name(format!("{prefix}offsets.npy")),
            index.with_file_name(format!("{prefix}packed.npy")),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;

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

    fn entry(frame: u32, hash: u32) -> u32 {
        (frame << FRAME_SHIFT) | hash
    }

    /// Builds a v1 index with three tracks: track 0 has two rows, track 1 has
    /// three, track 2 is empty. Returns the temporary directory holding it.
    fn fixture() -> (PathBuf, Vec<Vec<(u32, i32)>>) {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-track-postings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Per-track rows in (frame, hash) ascending order.
        let tracks: Vec<Vec<(u32, u32)>> =
            vec![vec![(0, 7), (2, 11)], vec![(1, 3), (1, 9), (5, 4)], vec![]];
        let mut packed = Vec::new();
        let mut offsets = vec![0u32];
        let mut expected = Vec::new();
        for track in &tracks {
            let mut rows = Vec::new();
            for &(frame, hash) in track {
                packed.push(entry(frame, hash));
                rows.push((hash, frame as i32));
            }
            expected.push(rows);
            offsets.push(packed.len() as u32);
        }

        let index = dir.join("police.track-postings.index.json");
        fs::write(
            &index,
            r#"{"version":1,"rows":5,"track_slots":3,"maximum_frame":651,"metadata_sha256":"deadbeef"}"#,
        )
        .unwrap();
        write_npy(&dir.join("police.track-postings.offsets.npy"), &offsets);
        write_npy(&dir.join("police.track-postings.packed.npy"), &packed);
        (dir, expected)
    }

    #[test]
    fn reads_each_track_and_reports_its_size() {
        let (dir, expected) = fixture();
        let index = dir.join("police.track-postings.index.json");
        let (offsets, packed) = TrackPostings::sibling_paths(&index).unwrap();
        let mut index = TrackPostings::open(&index, &offsets, &packed).unwrap();
        assert_eq!(index.track_count(), 3);
        assert_eq!(index.row_count(), 5);
        assert_eq!(index.metadata_sha256(), Some("deadbeef"));
        for (track, rows) in expected.iter().enumerate() {
            let got = index.rows(track as i64, 0, 4095).unwrap();
            assert_eq!(&got, rows, "track {track}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_are_a_closed_interval() {
        let (dir, _) = fixture();
        let index = dir.join("police.track-postings.index.json");
        let (offsets, packed) = TrackPostings::sibling_paths(&index).unwrap();
        let mut index = TrackPostings::open(&index, &offsets, &packed).unwrap();
        // Track 1 holds frames {1, 1, 5}. Asking [5, 5] keeps only frame 5.
        assert_eq!(index.rows(1, 5, 5).unwrap(), vec![(4, 5)]);
        // [1, 1] keeps the two frame-1 rows, in packed order.
        assert_eq!(index.rows(1, 1, 1).unwrap(), vec![(3, 1), (9, 1)]);
        // [2, 4] keeps nothing on track 1.
        assert!(index.rows(1, 2, 4).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn degenerate_ranges_and_tracks_do_not_panic() {
        let (dir, _) = fixture();
        let index = dir.join("police.track-postings.index.json");
        let (offsets, packed) = TrackPostings::sibling_paths(&index).unwrap();
        let mut index = TrackPostings::open(&index, &offsets, &packed).unwrap();
        // Empty track.
        assert!(index.rows(2, 0, 4095).unwrap().is_empty());
        // Out-of-range track (both ends).
        assert!(index.rows(-1, 0, 4095).unwrap().is_empty());
        assert!(index.rows(3, 0, 4095).unwrap().is_empty());
        assert!(index.rows(1_000_000, 0, 4095).unwrap().is_empty());
        // Inverted range.
        assert!(index.rows(0, 10, 5).unwrap().is_empty());
        // Range beyond maximum_frame clamps instead of panicking.
        assert_eq!(index.rows(0, 0, i64::MAX).unwrap().len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_truncated_offsets_and_packed() {
        let (dir, _) = fixture();
        let index = dir.join("police.track-postings.index.json");
        let (offsets, packed) = TrackPostings::sibling_paths(&index).unwrap();
        // Offsets say 5 rows but packed only holds 4: mismatch must be rejected,
        // not silently read out of bounds.
        write_npy(&dir.join("police.track-postings.packed.npy"), &[1, 2, 3, 4]);
        assert!(TrackPostings::open(&index, &offsets, &packed).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Synthetic speech-like bursts, so the end-to-end test exercises the real
    /// fingerprint/verification path instead of hand-made hashes.
    fn bursts(seed: u64) -> Vec<f32> {
        let rate = 11025usize;
        let mut sound = vec![0.0f32; 8 * rate];
        let mut state = seed | 1;
        let mut unit = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 40) as f64 / f64::from(1u32 << 24)
        };
        for _ in 0..160 {
            let room = sound.len() - rate;
            let start = (unit() * room as f64) as usize;
            let len = ((0.055 + unit() * 0.16) * rate as f64) as usize;
            let freq = 120.0 + unit() * 2200.0;
            let bend = (unit() - 0.5) * 900.0;
            for index in 0..len.min(sound.len() - start) {
                let time = index as f64 / rate as f64;
                let window =
                    0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / len.max(1) as f64).cos();
                sound[start + index] += (window
                    * (std::f64::consts::TAU * (freq * time + bend * time * time)).sin())
                    as f32;
            }
        }
        sound
    }

    /// End to end: build a per-track index from a synthetic recording, read the
    /// query window out of it through `TrackPostings`, and run the *real*
    /// `overlap::verify_rows` the police/NPC reference confirmation uses. The
    /// segment must be verified at the right origin; a foreign segment must not.
    #[test]
    fn reference_verification_accepts_a_window_read_from_the_index() {
        use crate::fingerprint::{Analyzer, HOP};
        let reference = bursts(913);
        let foreground = bursts(44);
        let analyzer = Analyzer::new();
        let mut rows = analyzer.hashes(&reference, 70.0); // (time, hash)
        rows.sort_unstable(); // (frame, hash) ascending, as the file layout expects

        let dir = std::env::temp_dir().join(format!(
            "hearclear-track-postings-e2e-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let packed: Vec<u32> = rows
            .iter()
            .map(|&(frame, hash)| entry(frame as u32, hash))
            .collect();
        let index = dir.join("track.track-postings.index.json");
        fs::write(
            &index,
            format!(
                r#"{{"version":1,"rows":{},"track_slots":1,"maximum_frame":651}}"#,
                packed.len()
            ),
        )
        .unwrap();
        write_npy(
            &dir.join("track.track-postings.offsets.npy"),
            &[0, packed.len() as u32],
        );
        write_npy(&dir.join("track.track-postings.packed.npy"), &packed);
        let (offsets, packed_path) = TrackPostings::sibling_paths(&index).unwrap();
        let mut reader = TrackPostings::open(&index, &offsets, &packed_path).unwrap();

        let rate = 11025usize;
        let start = (1.15 * rate as f64) as usize;
        let stop = start + (2.35 * rate as f64) as usize;
        let mixed: Vec<f32> = reference[start..stop]
            .iter()
            .zip(&foreground[start..stop])
            .map(|(known, other)| known + 3.0 * other)
            .collect();
        let center = (start / HOP) as i32;
        let frames = 1 + mixed.len() as i32 / HOP as i32;

        let window = reader
            .rows(0, i64::from(center + 1), i64::from(center + frames - 3))
            .unwrap();
        assert!(!window.is_empty(), "index returned no rows for the window");
        let rows_frame_hash: Vec<(i32, u32)> =
            window.iter().map(|&(hash, frame)| (frame, hash)).collect();
        let matched = crate::overlap::verify_rows(&analyzer, &rows_frame_hash, &mixed, center)
            .expect("per-track reference should verify the segment");
        assert!(
            (matched.0 - center).abs() <= 1,
            "origin {:?} center {center}",
            matched.0
        );

        // A window built from the wrong take must not confirm.
        let foreign: Vec<f32> = foreground[start..stop].to_vec();
        assert!(
            crate::overlap::verify_rows(&analyzer, &rows_frame_hash, &foreign, center).is_none()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Cross self-check against the *global* candidate postings: pick rows from
    /// the per-track index and prove the same `(track, frame)` pairs exist in
    /// the global postings, i.e. both indices are the same source and our
    /// decode is right. Needs the upstream pack.
    #[test]
    fn upstream_track_postings_match_the_global_postings() {
        let Ok(root) = std::env::var("HEARCLEAR_UPSTREAM_POLICE") else {
            return;
        };
        let mut library = crate::library::Library::open(
            std::path::Path::new(&root),
            "zh-Hans",
            crate::radio::Channel::Police,
        )
        .unwrap();
        println!("references notice: {:?}", library.reference_notice);
        let mut keys: Vec<i64> = library.tracks.keys().copied().collect();
        keys.sort_unstable();
        let mut out = Vec::new();
        let mut verified = 0usize;
        'outer: for &track in keys.iter().take(4000) {
            let rows = library
                .reference_rows(track, 0, 1_000_000)
                .unwrap()
                .unwrap_or_default();
            for &(frame, hash) in rows.iter().take(3) {
                out.clear();
                library.postings(hash, &mut out).unwrap();
                if out.is_empty() {
                    continue; // over the cap or absent globally: not a sample
                }
                let present = out
                    .iter()
                    .any(|&(n, time)| n == track && time == i64::from(frame));
                println!(
                    "track={track} frame={frame} hash={hash} global_hits={} present={present}",
                    out.len()
                );
                assert!(
                    present,
                    "per-track ({track},{frame},{hash}) missing from global postings"
                );
                verified += 1;
                if verified >= 10 {
                    break 'outer;
                }
            }
        }
        assert!(verified >= 10, "only verified {verified} samples");
        println!("cross-check OK: {verified} (track, frame, hash) triples agree");
    }

    /// Dumps `frame hash` rows for the given tracks so an upstream numpy script
    /// can be diffed against us. `HEARCLEAR_TRACK_DUMP_ROOT` = pack root,
    /// `HEARCLEAR_TRACK_DUMP` = comma-separated track ids.
    #[test]
    fn upstream_reference_rows_dump() {
        let (Ok(root), Ok(tracks)) = (
            std::env::var("HEARCLEAR_TRACK_DUMP_ROOT"),
            std::env::var("HEARCLEAR_TRACK_DUMP"),
        ) else {
            return;
        };
        let index =
            std::path::PathBuf::from(&root).join("police/unified.track-postings.index.json");
        let (offsets, packed) = TrackPostings::sibling_paths(&index).unwrap();
        let mut reader = TrackPostings::open(&index, &offsets, &packed).unwrap();
        for track in tracks.split(',') {
            let track: i64 = track.trim().parse().unwrap();
            let mut rows = reader.rows(track, 0, 1_000_000).unwrap();
            println!("== track {track} ==");
            for (hash, frame) in rows.drain(..) {
                println!("{frame} {hash}");
            }
        }
    }
}
