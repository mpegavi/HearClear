//! Build a GameSub-style resource directory, and bake a synthetic fixture from it.
//!
//! The runtime only ever *reads* a resource directory (`library::Library::open`).
//! Upstream keeps the writer in Python (`Library.add` + `ci_smoke.make_fixture`),
//! which is why the offline scorer needed a real recording to run against. This
//! module is the missing writer: it takes in-memory recordings, fingerprints them
//! with the very same `fingerprint::Analyzer` the matcher uses, and lays down the
//! `resources.json` + `library.sqlite` pair `Library::open` expects. `write_fixture`
//! then bakes a deterministic WAV + labels so CI can score without any recording.

use crate::{
    benchmark::Region,
    fingerprint::{self, Analyzer},
    radio::{Channel, Cue, EngineConfig},
    sqlite::Db,
    wav, Result,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// What a finished pack-time index looks like. Kept here (and not in
/// `stream_index`) so the CLI can print it without reaching into a private
/// module.
pub struct StreamIndexSummary {
    pub tracks: usize,
    pub rows: u64,
    pub bytes: u64,
    pub anchor_bits: u32,
}

/// Build the rolling-session index for a finished pack and write it beside the
/// waveform bank (`<root>/stream-index.bin`).
///
/// Upstream does this in a separate offline script (`build_stream_police.py`)
/// because runtime only ever reads the index. Same here: the pack builder runs
/// this once, the channel thread just memory-maps the result. The hash geometry
/// has to be `stream_extract`'s (512-point frames, 256 hop, two peaks), which is
/// why the index is rebuilt from decoded references instead of reused from the
/// windowed postings table.
pub fn build_pack_stream_index(
    root: &Path,
    language: &str,
    limit: Option<usize>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<StreamIndexSummary> {
    build_pack_stream_index_with(root, language, limit, progress, &|| false)
}

/// Same as [`build_pack_stream_index`], with a cancellation check between
/// reference lines. The installer uses this while building the index as part of
/// a police pack install, so Cancel stops the build and removes its temporary
/// buckets instead of leaving them in the staging directory.
pub fn build_pack_stream_index_with(
    root: &Path,
    language: &str,
    limit: Option<usize>,
    progress: &mut dyn FnMut(usize, usize),
    cancelled: &dyn Fn() -> bool,
) -> Result<StreamIndexSummary> {
    let buckets = root.join("stream-index.buckets");
    let index_path = root.join("stream-index.bin");
    let temporary = root.join("stream-index.bin.tmp");
    let bindings_path = crate::stream_index::bindings_path(&index_path);
    let bindings_temporary = {
        let mut name = bindings_path.as_os_str().to_os_string();
        name.push(".tmp");
        PathBuf::from(name)
    };
    let cleanup = || {
        let _ = fs::remove_dir_all(&buckets);
        let _ = fs::remove_file(&temporary);
        let _ = fs::remove_file(&bindings_temporary);
    };
    if cancelled() {
        return Err("stream index build cancelled".into());
    }
    let result = (|| {
        let library = crate::library::Library::open(root, language, Channel::Police)?;
        let path = library
            .waveform_path
            .clone()
            .ok_or("this pack has no waveform bank to decode")?;
        let (resource, revision, fingerprint) = library.waveform_binding()?;
        let mut bank =
            crate::police_waveform::Bank::open(&path, &resource, &revision, &fingerprint)?;
        let mut binding = serde_json::Map::new();
        binding.insert(
            resource.clone(),
            serde_json::Value::String(revision.clone()),
        );
        let mut bindings_bytes = serde_json::to_vec(&serde_json::Value::Object(binding))?;
        bindings_bytes.push(b'\n');
        fs::write(&bindings_temporary, bindings_bytes)?;
        let _ = fs::remove_dir_all(&buckets);
        let mut writer = crate::stream_index::UpstreamWriter::new(&buckets, &resource)?;
        let mut tracks: Vec<(i64, f64)> = library
            .tracks
            .iter()
            .map(|(&track, info)| (track, info.duration))
            .collect();
        tracks.sort_unstable_by_key(|&(track, _)| track);
        let total = limit.map_or(tracks.len(), |limit| limit.min(tracks.len()));
        for (done, &(track, duration)) in tracks.iter().take(total).enumerate() {
            if cancelled() {
                return Err("stream index build cancelled".into());
            }
            if let Ok(Some(pcm)) = bank.reference(track, duration) {
                let id = library.stream_identity(track);
                writer.add(&id, &pcm);
            }
            if done % 5_000 == 0 {
                progress(done, total);
            }
        }
        if cancelled() {
            return Err("stream index build cancelled".into());
        }
        progress(total, total);
        let stats = writer.finish(&index_path)?;
        if let Err(error) = fs::rename(&bindings_temporary, &bindings_path) {
            let _ = fs::remove_file(&index_path);
            return Err(error.into());
        }
        Ok(StreamIndexSummary {
            tracks: stats.tracks,
            rows: stats.rows,
            bytes: stats.bytes,
            anchor_bits: stats.anchor_bits,
        })
    })();
    if result.is_err() {
        cleanup();
    }
    result
}

/// One recording to fold into the database. `samples` is mono at `rate`.
pub struct Recording {
    pub audio_id: String,
    pub samples: Vec<f32>,
    pub rate: u32,
    pub cues: Vec<Cue>,
}

fn exec(db: &Db, sql: &str) -> Result<()> {
    db.prepare(sql)?.step()?;
    Ok(())
}

/// Write `root/library.sqlite` and `root/resources.json` for `channel`.
pub(crate) fn build_resource(
    root: &Path,
    channel: Channel,
    config: &EngineConfig,
    recordings: &[Recording],
) -> Result<()> {
    fs::create_dir_all(root)?;
    let database_path = root.join("library.sqlite");
    let _ = fs::remove_file(&database_path);
    let db = Db::create(&database_path)?;

    exec(
        &db,
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    )?;
    exec(
        &db,
        // `title` and `info` are read by Library::track_title / is_podcast; keep
        // them so a fixture-built library behaves like a real one instead of
        // failing with "no such column" the first time a caption is titled.
        "CREATE TABLE tracks (n INTEGER PRIMARY KEY, id TEXT NOT NULL, duration REAL NOT NULL, \
         title TEXT NOT NULL DEFAULT '', info TEXT NOT NULL DEFAULT '{}')",
    )?;
    exec(
        &db,
        "CREATE TABLE cue (n INTEGER NOT NULL, a REAL, b REAL, src TEXT, zh TEXT, speaker TEXT)",
    )?;
    exec(
        &db,
        "CREATE TABLE fp (h INTEGER NOT NULL, n INTEGER NOT NULL, t INTEGER NOT NULL)",
    )?;
    exec(&db, "CREATE INDEX fp_hash ON fp (h)")?;
    exec(&db, "CREATE INDEX fp_track ON fp (n, t)")?;
    // The matcher refuses a database whose fingerprint signature disagrees with
    // the engine configuration; keep the two in lockstep.
    let signature = json!([1.0, f64::from(config.rate), config.density, 512.0, 256.0]).to_string();
    for (key, value) in [
        ("fingerprint", signature.as_str()),
        ("resource_id", "synthetic-fixture"),
        ("audio_revision", "1"),
    ] {
        let mut row = db.prepare("INSERT INTO meta (key, value) VALUES (?1, ?2)")?;
        row.text_arg(1, key)?;
        row.text_arg(2, value)?;
        row.step()?;
    }

    let analyzer = Analyzer::new();
    let buckets = root.join("stream-index.buckets");
    let _ = fs::remove_dir_all(&buckets);
    let mut stream = crate::stream_index::UpstreamWriter::new(&buckets, "synthetic-fixture")?;
    exec(&db, "BEGIN")?;
    for (index, recording) in recordings.iter().enumerate() {
        let n = index as i64;
        let mono = fingerprint::resample(&recording.samples, recording.rate, config.rate);
        let duration = mono.len() as f64 / f64::from(config.rate);
        if !(duration > 0.0) {
            continue;
        }
        let mut row = db.prepare(
            "INSERT INTO tracks (n, id, duration, title, info) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        row.integer_arg(1, n)?;
        row.text_arg(2, &recording.audio_id)?;
        row.real_arg(3, duration)?;
        row.text_arg(4, &recording.audio_id)?;
        row.text_arg(
            5,
            &json!({ "title": recording.audio_id, "source": "synthetic" }).to_string(),
        )?;
        row.step()?;
        for (frame, hash) in analyzer.hashes(&mono, config.density) {
            let mut row = db.prepare("INSERT INTO fp (h, n, t) VALUES (?1, ?2, ?3)")?;
            row.integer_arg(1, i64::from(hash))?;
            row.integer_arg(2, n)?;
            row.integer_arg(3, i64::from(frame))?;
            row.step()?;
        }
        // 合成夹具也写成上游 GSSTRM03 格式，让测试覆盖运行期真实读取路径。
        let played = fingerprint::resample(
            &recording.samples,
            recording.rate,
            crate::stream_extract::RATE,
        );
        stream.add(&recording.audio_id, &played);
        for cue in &recording.cues {
            // Drop malformed windows on import the way upstream does
            // (subtitles.py:36-39): a non-finite or inverted range would
            // poison every later seek and lyric window.
            if !(cue.start.is_finite() && cue.end.is_finite())
                || !(0.0..cue.end).contains(&cue.start)
            {
                continue;
            }
            let mut row = db.prepare(
                "INSERT INTO cue (n, a, b, src, zh, speaker) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            row.integer_arg(1, n)?;
            row.real_arg(2, cue.start)?;
            row.real_arg(3, cue.end)?;
            row.text_arg(4, &cue.source)?;
            row.text_arg(5, &cue.translation)?;
            row.text_arg(6, &cue.speaker)?;
            row.step()?;
        }
    }
    exec(&db, "COMMIT")?;
    drop(db);
    let index_path = root.join("stream-index.bin");
    if stream.has_records() {
        stream.finish(&index_path)?;
        fs::write(
            crate::stream_index::bindings_path(&index_path),
            "{\"synthetic-fixture\":\"1\"}\n",
        )?;
    } else {
        // Silent or very short fixtures have no fingerprints to index.
        drop(stream);
        let _ = fs::remove_dir_all(&buckets);
        let _ = fs::remove_file(&index_path);
        let _ = fs::remove_file(crate::stream_index::bindings_path(&index_path));
    }

    let manifest = json!({
        "version": 1,
        "resources": [{
            "id": channel.id(),
            "backend": "landmark",
            "database": "library.sqlite"
        }]
    });
    fs::write(
        root.join("resources.json"),
        format!("{}\n", serde_json::to_string_pretty(&manifest)?),
    )?;
    Ok(())
}

/// One deterministic line per track. Each track is white noise pushed through a
/// one-pole low-pass whose corner differs per track, so the spectral tilt (and
/// therefore the landmark peaks) differ while the exact waveform stays
/// reproducible on every machine.
fn signal(seed: &mut u64, len: usize, rate: u32, index: usize) -> Vec<f32> {
    // Corner from 400 Hz up to ~3 kHz across tracks.
    let alpha = (0.08 + 0.12 * index as f64).min(0.85);
    let mut low = 0.0f64;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let white = ((*seed >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.9;
        low += alpha * (white - low);
        // Mix tilted noise with a little of the raw noise so there are still
        // high-frequency peaks to lock onto.
        out.push(((low * 0.8 + white * 0.2) * 0.8) as f32);
    }
    let _ = rate;
    out
}

/// Bake `count` distinct recordings into one timeline, and return the samples,
/// the recordings that back the database, and the labels the scorer checks.
pub fn synthesize(
    count: usize,
    seconds: f64,
    rate: u32,
) -> (Vec<f32>, Vec<Recording>, Vec<Region>) {
    let gap = 0.8;
    let lead = 0.5;
    let per = (seconds * f64::from(rate)).round() as usize;
    let gap_len = (gap * f64::from(rate)).round() as usize;
    let lead_len = (lead * f64::from(rate)).round() as usize;

    let mut timeline = vec![0.0f32; lead_len];
    let mut recordings = Vec::new();
    let mut regions = Vec::new();
    let mut seed = 0x1234_5678_9abc_def0u64;
    for index in 0..count {
        let samples = signal(&mut seed, per, rate, index);
        let start = timeline.len() as f64 / f64::from(rate);
        timeline.extend_from_slice(&samples);
        let end = timeline.len() as f64 / f64::from(rate);
        let audio_id = format!("fixture-{index:02}");
        recordings.push(Recording {
            audio_id: audio_id.clone(),
            samples: samples.clone(),
            rate,
            cues: vec![Cue {
                start: 0.0,
                end: seconds,
                source: format!("synthetic line {index}"),
                translation: String::new(),
                speaker: "fixture".into(),
            }],
        });
        // Skip the first moment of each line: the matcher needs a window of
        // audio before it can lock, and upstream's benchmark does not score the
        // lock-in either. Scoring it would just count the previous line's tail.
        let settle = seconds.min(1.2);
        regions.push(Region {
            start: start + settle,
            end,
            audio_id,
            offset: settle,
            ambiguous: false,
        });
        if index + 1 < count {
            timeline.extend(std::iter::repeat(0.0).take(gap_len));
        }
    }
    (timeline, recordings, regions)
}

/// The rate the fixture is played back at, deliberately not the library's.
pub const PLAYED_RATE: u32 = 48_000;

/// Play the timeline back the way the game would: another sample grid, a
/// quieter mix, and a noise floor under it.
fn degrade(timeline: &[f32], from: u32, to: u32) -> Vec<f32> {
    let resampled = fingerprint::resample(timeline, from, to);
    let mut seed = 0x0f0f_0f0f_dead_beefu64;
    resampled
        .into_iter()
        .map(|sample| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let noise = ((seed >> 40) as f32 / (1u32 << 24) as f32 - 0.5) * 0.004;
            sample * 0.72 + noise
        })
        .collect()
}

/// Write a complete, scoreable fixture under `dir` and return `dir`.
///
/// Afterwards `hearclear-check --score <dir> <dir>/fixture.wav <dir>/labels.json`
/// runs the matcher against it with no external recording.
pub fn write_fixture(dir: &Path, count: usize, seconds: f64) -> Result<PathBuf> {
    write_channel_fixture(dir, Channel::Radio, count, seconds)
}

/// The same fixture for any channel. The police channel is the interesting one:
/// it is the only channel that searches on its own thread, so it is the only
/// one whose fixture exercises the hand-off between the search and the player.
pub fn write_channel_fixture(
    dir: &Path,
    channel: Channel,
    count: usize,
    seconds: f64,
) -> Result<PathBuf> {
    let dir = dir.to_path_buf();
    fs::create_dir_all(&dir)?;
    let rate = 44_100;
    let (timeline, recordings, regions) = synthesize(count, seconds, rate);
    let config = EngineConfig::default();
    build_resource(&dir, channel, &config, &recordings)?;
    // The played side is not the stored side. Upstream renders the clip at a
    // different rate, quieter, and with noise on top (`ci_smoke.py:41-48`) so
    // the matcher is measured against something the game could actually hand
    // it, not against the exact samples the library was built from.
    let played = degrade(&timeline, rate, PLAYED_RATE);
    wav::write_pcm16(&dir.join("fixture.wav"), PLAYED_RATE, &played)?;
    fs::write(
        dir.join("labels.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({ "regions": regions }))?
        ),
    )?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{resource_present, Library};

    fn scratch(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("hearclear-fix-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn a_built_resource_opens_and_finds_every_track() {
        let dir = scratch("build");
        let (_, recordings, regions) = synthesize(3, 2.0, 44_100);
        build_resource(&dir, Channel::Radio, &EngineConfig::default(), &recordings).unwrap();
        assert!(resource_present(&dir, Channel::Radio).unwrap());
        let mut library = Library::open(&dir, "zh-Hans", Channel::Radio).unwrap();
        assert_eq!(library.tracks.len(), 3);
        // Every labelled recording must have postings behind it.
        for region in &regions {
            let track = library
                .tracks
                .iter()
                .find(|(_, track)| track.id == region.audio_id)
                .map(|(id, _)| *id)
                .expect("track present");
            let rows = library
                .reference_rows(track, 0, 1_000_000)
                .unwrap()
                .unwrap();
            assert!(
                !rows.is_empty(),
                "no reference rows for {}",
                region.audio_id
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_built_resource_reads_back_titles_and_podcast_flags() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("hearclear-builder-title-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_fixture(&dir, 2, 2.0)?;
        let library = crate::library::Library::open(&dir, "zh-Hans", Channel::Radio)?;
        assert_eq!(library.track_title(0)?.0, "fixture-00");
        assert!(!library.is_podcast(0)?);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn malformed_cue_windows_are_dropped_on_build() -> Result<()> {
        let dir = scratch("cues");
        let recording = Recording {
            audio_id: "bad".into(),
            samples: vec![0.0; 4_410],
            rate: 44_100,
            cues: vec![
                Cue {
                    start: 1.0,
                    end: 0.5,
                    source: "inverted".into(),
                    translation: String::new(),
                    speaker: String::new(),
                },
                Cue {
                    start: 0.5,
                    end: 1.0,
                    source: "good".into(),
                    translation: String::new(),
                    speaker: String::new(),
                },
            ],
        };
        build_resource(&dir, Channel::Radio, &EngineConfig::default(), &[recording])?;
        let library = Library::open(&dir, "zh-Hans", Channel::Radio)?;
        let cues = library.cues(0)?;
        assert_eq!(cues.len(), 1, "{:?}", cues.len());
        assert_eq!(cues[0].source, "good");
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_fixture_scores_without_any_real_recording() {
        let dir = scratch("score");
        write_fixture(&dir, 2, 2.0).unwrap();
        assert!(dir.join("fixture.wav").is_file());
        assert!(dir.join("labels.json").is_file());
        let labels: crate::benchmark::Labels =
            serde_json::from_str(&fs::read_to_string(dir.join("labels.json")).unwrap()).unwrap();
        assert_eq!(labels.regions.len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_npc_package_keeps_its_conversation_scope() -> Result<()> {
        // The conversation catalog is the NPC text consensus and the scoped
        // conversation groups. When a package ships one in its manifest, it has
        // to be read for the NPC channel too, otherwise every NPC candidate is
        // dropped for having no text to agree with.
        let dir = scratch("npc-scope");
        let (_, recordings, _) = synthesize(2, 2.0, 44_100);
        build_resource(&dir, Channel::Npc, &EngineConfig::default(), &recordings).unwrap();
        let mut clips = serde_json::Map::new();
        for recording in &recordings {
            clips.insert(
                recording.audio_id.clone(),
                json!({ "acoustic_id": recording.audio_id, "context": "ctx0" }),
            );
        }
        let catalog = json!({
            "version": 1,
            "resource_id": "synthetic-fixture",
            "audio_revision": "1",
            "clips": clips,
            "topics": [{
                "id": "TOPIC",
                "slots": [{ "number": 1, "role": "INITIATOR", "contexts": ["ctx0"] }]
            }]
        });
        fs::write(
            dir.join("conversations.json"),
            format!("{}\n", serde_json::to_string_pretty(&catalog)?),
        )?;
        let manifest_path = dir.join("resources.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
        manifest["resources"][0]["conversations"] = json!("conversations.json");
        fs::write(
            &manifest_path,
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;
        let library = Library::open(&dir, "zh-Hans", Channel::Npc)?;
        assert!(
            !library.npc_scope.is_empty(),
            "the NPC package lost its conversation scope"
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_cancelled_stream_index_build_leaves_no_temporary_buckets() {
        let dir = scratch("stream-cancel");
        fs::create_dir_all(&dir).unwrap();
        let result = build_pack_stream_index_with(&dir, "zh-Hans", None, &mut |_, _| {}, &|| true);
        assert!(result.is_err());
        assert!(!dir.join("stream-index.buckets").exists());
        assert!(!dir.join("stream-index.bin.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }
}
