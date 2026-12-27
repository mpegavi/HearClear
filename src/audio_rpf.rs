//! 电台节目的录音哈希索引：从游戏 `audio.rpf` 的元数据表（或资源目录里上游格式的
//! `radio/recordings.v1.json`）得到「entry hash → 电台库 track」。
//!
//! 电台库（tracks.info）里只有 stream / 波形 / 时长，没有电台节目自己的 entry hash；
//! 游戏电台槽位读出来的是 `audio.rpf` 录音条目里的 32 位 entry hash（歌曲的 entry
//! hash 就是音乐库的 `game_recording.hash`）。这里按 LeonidaSub（MIT License，
//! 见 THIRD_PARTY.md）的 `leonida-pack/src/index_radio.rs` 与
//! `index_radio/metadata.rs` 移植：只读 `audio.rpf` 的三张表（bank / entry / sound），
//! 校验 1.0.2.1 的表布局后解压解析，再按 stream / 时长 / 波形对到电台库的独立节目
//! （新闻、广告、口播、台标、banter、talk、show、播客）；叠在歌上的 DJ 插入语音
//! （`speech`）不算站台曲目，不在索引里。对不上或找不到档案时返回空表，调用方
//! 退回原来的哈希/时长兜底。

use crate::library::Track;
use crate::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    sync::Mutex,
};

const BANKS: Range<usize> = 0x8000..0x2d770;
const ENTRIES: Range<usize> = 0x74e000..0xaaa250;
const SOUNDS: Range<usize> = 0xb02000..0x1088180;
/// 1.0.2.1 的三段元数据解压后的 SHA-256（与上游相同的版本校验）。
const METADATA_SHA256: &str = "24e205912092a7bd16757ea9db8fa4363dc04e2900ab363fb18a465a305cf996";
/// 独立的电台节目类别；`speech` 是歌曲上叠加的 DJ 口播/插入，不算站台曲目。
const PROGRAM_CATEGORIES: [&str; 8] = [
    "news",
    "advert",
    "banter",
    "ident",
    "show",
    "talk",
    "podcast",
    "mixed_radio",
];

/// `audio.rpf` 里一条独立录音（entry）的元数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub entry_hash: u32,
    pub duration_ms: u32,
    pub bank: u32,
    pub bank_size: u32,
    pub wave: u32,
}

/// 上游 `recordings.v1.json` 文件名（相对电台库目录）。
pub const RECORDINGS_FILE: &str = "recordings.v1.json";

static GAME_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static PARSED: Mutex<Option<(PathBuf, std::result::Result<Vec<Source>, String>)>> =
    Mutex::new(None);

/// 游戏进程所在目录（Windows 插件在启动时写入；其它平台/测试为 None）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_game_dir(dir: PathBuf) {
    if let Ok(mut slot) = GAME_DIR.lock() {
        *slot = Some(dir);
    }
}

/// 读 `audio.rpf` 里的独立录音元数据。只读三段元数据表，不解码音频。
pub fn read(path: &Path) -> Result<Vec<Source>> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    for range in [BANKS, ENTRIES, SOUNDS] {
        file.seek(SeekFrom::Start(range.start as u64))?;
        let start = bytes.len();
        bytes.resize(start + range.len(), 0);
        file.read_exact(&mut bytes[start..])?;
    }
    if !bytes.is_empty() && sha256_hex(&bytes) != METADATA_SHA256 {
        return Err("unsupported audio.rpf metadata (expected build 1.0.2.1)".into());
    }
    let (banks, rest) = bytes.split_at(BANKS.len());
    let (entries, sounds) = rest.split_at(ENTRIES.len());
    let mut bank_data = Vec::new();
    let mut entry_data = Vec::new();
    let mut sound_data = Vec::new();
    unpack(banks, &mut bank_data)?;
    unpack(entries, &mut entry_data)?;
    // 音效表中间夹着三段未压缩的 64 KiB 块。
    let (head, rest) = sounds.split_at(0xcf68e0 - SOUNDS.start);
    let (raw, tail) = rest.split_at(3 * 65536);
    unpack(head, &mut sound_data)?;
    sound_data.extend_from_slice(raw);
    unpack(tail, &mut sound_data)?;
    sources(&bank_data, &entry_data, &sound_data)
        .ok_or_else(|| "invalid radio catalog in audio.rpf".into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn unpack(mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
    while !input.is_empty() {
        let mut decoder = flate2::bufread::ZlibDecoder::new(input);
        let n = decoder.by_ref().take(65537).read_to_end(out)?;
        let used = decoder.total_in() as usize;
        if used == 0 || n > 65536 {
            return Err("invalid audio.rpf block".into());
        }
        let aligned = used.next_multiple_of(16);
        input = input
            .get(aligned..)
            .ok_or("truncated audio.rpf block")?;
    }
    Ok(())
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 表里存的是「元素个数 + 定长数组」，读出数组并让游标越过它。
fn array<'a>(bytes: &mut &'a [u8], width: usize) -> Option<&'a [u8]> {
    let size = (word(bytes, 0)? as usize).checked_mul(width)?;
    let (items, rest) = bytes.get(4..)?.split_at_checked(size)?;
    *bytes = rest;
    Some(items)
}

struct Catalog<'a> {
    records: HashMap<u32, &'a [u8]>,
    references: &'a [u8],
}

impl<'a> Catalog<'a> {
    fn parse(bytes: &'a [u8], kind: u32) -> Option<Self> {
        if word(bytes, 0)? != kind {
            return None;
        }
        let mut rest = &bytes[4..];
        let payload = array(&mut rest, 1)?;
        array(&mut rest, 1)?; // names
        array(&mut rest, 1)?; // name offsets
        let mut offsets = Vec::new();
        let table = array(&mut rest, 8)?;
        for row in table.chunks_exact(8) {
            offsets.push((word(row, 4)? as usize, word(row, 0)?));
        }
        offsets.sort_unstable();
        offsets.push((payload.len(), 0));
        let mut records = HashMap::with_capacity(offsets.len());
        for pair in offsets.windows(2) {
            let (start, hash) = pair[0];
            records.insert(hash, payload.get(start..pair[1].0)?);
        }
        for _ in 0..3 {
            array(&mut rest, 4)?;
        }
        Some(Self {
            records,
            references: array(&mut rest, 8)?,
        })
    }

    fn follow(&self, record: &[u8], offset: usize) -> Option<u32> {
        let index = word(record, offset)? as usize;
        word(self.references, index.checked_mul(8)?)
    }
}

fn sources(banks: &[u8], entries: &[u8], sounds: &[u8]) -> Option<Vec<Source>> {
    let banks = Catalog::parse(banks, 26)?;
    let table = banks.records.values().find(|bank| bank.first() == Some(&27))?;
    let mut bank_rows = table.get(8..)?;
    let mut sizes = HashMap::new();
    for row in array(&mut bank_rows, 24)?.chunks_exact(24) {
        sizes.insert(word(row, 0)?, word(row, 4)?);
    }
    let entries = Catalog::parse(entries, 86)?;
    let sounds = Catalog::parse(sounds, 166)?;
    // 只收单音效、单波形的独立录音。
    let mut result = Vec::new();
    for (&entry_hash, entry) in &entries.records {
        if entry.len() != 20 || entry[0] != 15 || word(entry, 8)? != entry_hash {
            continue;
        }
        let Some(sound) = entries
            .follow(entry, 12)
            .and_then(|hash| sounds.records.get(&hash))
        else {
            continue;
        };
        if sound.len() != 25 || sound[0] != 8 || sound[20] != 1 {
            continue;
        }
        let Some(wave) = sounds
            .follow(sound, 21)
            .and_then(|hash| sounds.records.get(&hash))
        else {
            continue;
        };
        let offset = match (wave.first(), wave.len()) {
            (Some(12), 13 | 21) => 2,
            (Some(12), 16) => 5,
            _ => continue,
        };
        let bank = word(wave, offset)?;
        if let Some(&bank_size) = sizes.get(&bank) {
            result.push(Source {
                entry_hash,
                bank,
                bank_size,
                wave: word(wave, offset + 4)?,
                duration_ms: word(sound, 15)?,
            });
        }
    }
    Some(result)
}

fn hex(value: &Value) -> Option<u32> {
    u32::from_str_radix(value.as_str()?.trim_start_matches("0x"), 16).ok()
}

/// 这条录音是不是电台库里这一条节目：时长、bank 大小、预估时长、波形引用都要对得上。
fn compatible(source: &Source, info: &Value, duration: f64, mixed: bool) -> bool {
    let ms = f64::from(source.duration_ms);
    if !duration.is_finite() || (duration * 1000.0 - ms).abs() > 70.0 {
        return false;
    }
    if mixed {
        return hex(&info["bank_container_hashes"]) == Some(source.bank);
    }
    if info["bank_size"].as_u64() != Some(u64::from(source.bank_size))
        || !info["duration_estimate"]
            .as_f64()
            .is_some_and(|estimate| (estimate * 1000.0 - ms).abs() <= 5.001)
    {
        return false;
    }
    match info.get("wave_references") {
        None => true,
        Some(Value::Array(waves)) => {
            waves.is_empty()
                || waves.iter().any(|wave| {
                    hex(&wave["bank_hash"]) == Some(source.bank)
                        && hex(&wave["wave_hash"]) == Some(source.wave)
                })
        }
        _ => false,
    }
}

/// 把录音条目对到电台库的 track 行：返回 entry hash → track 行号。
/// 只收独立节目；一条曲目对不上唯一录音或同一个录音被两条曲目认领时跳过那一条。
pub fn recordings<I>(sources: &[Source], rows: I) -> HashMap<u32, i64>
where
    I: IntoIterator<Item = (i64, String, f64, String)>,
{
    let mut by_stream: HashMap<u32, Vec<&Source>> = HashMap::new();
    for source in sources {
        by_stream
            .entry(source.wave & 0x1fff_ffff)
            .or_default()
            .push(source);
    }
    let mut map: HashMap<u32, Option<i64>> = HashMap::new();
    for (track, audio_id, duration, info) in rows {
        let Ok(info) = serde_json::from_str::<Value>(&info) else {
            continue;
        };
        let category = info["refs"][0]["category"].as_str().unwrap_or_default();
        if !PROGRAM_CATEGORIES.contains(&category) {
            continue;
        }
        let Some((_, suffix)) = audio_id.rsplit_once('_') else {
            continue;
        };
        let Ok(stream) = u32::from_str_radix(suffix, 16) else {
            continue;
        };
        if stream == 0 {
            continue;
        }
        let mixed = category == "mixed_radio";
        if !mixed && hex(&info["stream_id"]) != Some(stream) {
            continue;
        }
        let mut candidates = by_stream
            .get(&stream)
            .into_iter()
            .flatten()
            .filter(|source| compatible(source, &info, duration, mixed));
        let Some(source) = candidates.next() else {
            continue;
        };
        if candidates.next().is_some() {
            continue;
        }
        map.entry(source.entry_hash)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(track));
    }
    map.into_iter()
        .filter_map(|(hash, track)| track.map(|track| (hash, track)))
        .collect()
}

/// 读上游格式的 `recordings.v1.json`（LeonidaSub 的 `leonida-pack index_radio`
/// 生成）：audio_revision 必须和电台库一致，音频 id 必须在本库里、时长相差不超过
/// 100ms、entry hash 与曲目都不重复，否则整张表不用。
pub fn read_recordings_json(
    path: &Path,
    audio_revision: Option<&str>,
    tracks: &HashMap<i64, Track>,
) -> Option<HashMap<u32, i64>> {
    let text = std::fs::read_to_string(path).ok()?;
    let document: Value = serde_json::from_str(&text).ok()?;
    let revision = document["audio_revision"].as_str()?.trim();
    let expected = audio_revision?.trim();
    if revision.is_empty() || revision != expected {
        return None;
    }
    let rows = document["recordings"].as_array()?;
    if rows.is_empty() {
        return None;
    }
    let mut by_id: HashMap<&str, i64> = HashMap::with_capacity(tracks.len());
    for (&row, track) in tracks {
        by_id.insert(track.id.as_str(), row);
    }
    // 单条不合规只跳过那一条（库里没有这个 audio_id、时长对不上、重复的曲目），
    // 不再整张表作废：上游同样改成逐条跳过 + 撞号的 entry hash 谁都不给。
    let mut map = HashMap::with_capacity(rows.len());
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    let mut collided = std::collections::HashSet::new();
    for entry in rows {
        let Some(entry_hash) = entry["entry_hash"].as_u64().and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let Some(duration_ms) = entry["duration_ms"].as_u64() else {
            continue;
        };
        let Some(audio_id) = entry["audio_id"].as_str() else {
            continue;
        };
        let Some(&track_row) = by_id.get(audio_id) else {
            continue;
        };
        let track = &tracks[&track_row];
        if matches!(entry_hash, 0 | u32::MAX)
            || !(1_001..10_800_000).contains(&duration_ms)
            || !track.duration.is_finite()
            || (track.duration * 1000.0 - duration_ms as f64).abs() > 100.0
            || !seen.insert(track_row)
            || collided.contains(&entry_hash)
        {
            continue;
        }
        if map.insert(entry_hash, track_row).is_some() {
            // 同一个 entry hash 被两条曲目认领：这条哈希谁都不给。
            map.remove(&entry_hash);
            collided.insert(entry_hash);
        }
    }
    (!map.is_empty()).then_some(map)
}

fn shallow_find(dir: &Path, depth: usize) -> Option<PathBuf> {
    let direct = dir.join("audio.rpf");
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = shallow_find(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_archive(game_dir: Option<&Path>, resource_root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(game) = game_dir {
        candidates.push(game.join("audio.rpf"));
        candidates.push(game.join("audio").join("audio.rpf"));
        candidates.push(game.join("x64").join("audio").join("audio.rpf"));
        for ancestor in game.ancestors().skip(1).take(2) {
            candidates.push(ancestor.join("audio.rpf"));
        }
    }
    for ancestor in resource_root.ancestors().take(12) {
        candidates.push(ancestor.join("audio.rpf"));
        if let Ok(text) = std::fs::read_to_string(ancestor.join("game-dir.txt")) {
            let line = text.trim_start_matches('\u{feff}').trim().trim_matches('"');
            if !line.is_empty() {
                let dir = ancestor.join(line);
                candidates.push(dir.join("audio.rpf"));
            }
        }
    }
    if let Some(found) = candidates.into_iter().find(|candidate| candidate.is_file()) {
        return Some(found);
    }
    // 约定路径都没有时，在游戏目录里浅扫两层（有些版本把 audio.rpf 放在子目录）。
    shallow_find(game_dir?, 2)
}

/// 解析（并按档案缓存）找到的 `audio.rpf` 录音条目。`None` = 没找到档案；
/// `Some(Err(..))` = 找到了但读不了/版本不对（缓存里也记着，不反复读盘）。
fn archive_sources(
    game_dir: Option<&Path>,
    resource_root: &Path,
) -> Option<std::result::Result<Vec<Source>, String>> {
    let archive = find_archive(game_dir, resource_root)?;
    let parsed = {
        if let Ok(cache) = PARSED.lock() {
            if let Some((_, result)) = cache.as_ref().filter(|(path, _)| *path == archive) {
                return Some(result.clone());
            }
        }
        let parsed = read(&archive).map_err(|error| error.to_string());
        if let Ok(mut cache) = PARSED.lock() {
            *cache = Some((archive, parsed.clone()));
        }
        parsed
    };
    Some(parsed)
}

/// 电台库打开时调用：先试资源目录里上游格式的 `recordings.v1.json`，没有就找游戏
/// `audio.rpf` 现算。返回 entry hash → track 行号（可能为空），以及一句给日志的说明。
pub fn resolve(
    resource_root: &Path,
    audio_revision: Option<&str>,
    tracks: &HashMap<i64, Track>,
    rows: &[(i64, String, String)],
) -> (HashMap<u32, i64>, String) {
    let mut rejected = String::new();
    let json = [
        resource_root.join(RECORDINGS_FILE),
        resource_root.join("radio").join(RECORDINGS_FILE),
    ]
    .into_iter()
    .find(|path| path.is_file());
    if let Some(json) = json {
        if let Some(map) = read_recordings_json(&json, audio_revision, tracks) {
            let notice = format!("{RECORDINGS_FILE}: {} programs", map.len());
            return (map, notice);
        }
        rejected = format!("{RECORDINGS_FILE} rejected; ");
    }
    let game_dir = GAME_DIR.lock().ok().and_then(|slot| slot.clone());
    let sources = match archive_sources(game_dir.as_deref(), resource_root) {
        Some(Ok(sources)) => sources,
        Some(Err(reason)) => {
            return (
                HashMap::new(),
                format!("{rejected}audio.rpf unreadable: {reason}"),
            )
        }
        None => {
            return (
                HashMap::new(),
                format!("{rejected}{RECORDINGS_FILE} / audio.rpf not found"),
            )
        }
    };
    let rows = rows.iter().map(|(track, id, info)| {
        let duration = tracks.get(track).map_or(0.0, |entry| entry.duration);
        (*track, id.clone(), duration, info.clone())
    });
    let map = recordings(&sources, rows);
    (
        map.clone(),
        format!(
            "audio.rpf: {} programs ({} recordings)",
            map.len(),
            sources.len()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn radio_catalog_follows_reference_indices_and_bounds_checks_lengths() {
        // IDs and payload offsets are deliberately in different orders.
        let words: [u32; 17] = [42, 8, 110, 220, 0, 0, 2, 22, 4, 11, 0, 0, 0, 0, 1, 77, 0];
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let catalog = Catalog::parse(&bytes, 42).unwrap();
        assert_eq!(word(catalog.records[&11], 0), Some(110));
        assert_eq!(word(catalog.records[&22], 0), Some(220));
        assert_eq!(catalog.follow(&0u32.to_le_bytes(), 0), Some(77));
        assert_eq!(catalog.follow(&1u32.to_le_bytes(), 0), None);
        assert!(Catalog::parse(&bytes, 99).is_none());
        for n in 0..bytes.len() {
            assert!(Catalog::parse(&bytes[..n], 42).is_none());
        }
    }

    #[test]
    fn recordings_match_unique_programs_only() {
        let news = |track: i64, stream: &str, duration: f64, estimate: f64, bank_size: u64| {
            (
                track,
                format!("audio_1_00000000_{stream:0>8}"),
                duration,
                json!({"refs": [{"category": "news"}], "stream_id": stream,
                       "duration_estimate": estimate, "bank_size": bank_size})
                .to_string(),
            )
        };
        let tracks: Vec<(i64, String, f64, String)> = vec![
            news(0, "31", 60.04, 60.0, 128),
            (
                1,
                "audio_1_00000000_00000031".into(),
                60.04,
                json!({"refs": [{"category": "mixed_radio"}], "stream_id": "0",
                       "bank_container_hashes": "b"})
                .to_string(),
            ),
            (
                2,
                "audio_1_00000000_00000031".into(),
                60.04,
                json!({"refs": [{"category": "speech"}]}).to_string(),
            ),
            news(3, "32", 65.0, 65.0, 200),
        ];
        let source = |entry_hash, bank, bank_size| Source {
            entry_hash,
            bank,
            bank_size,
            wave: 0xe000_0031,
            duration_ms: 60_000,
        };
        let mut sources = vec![source(101, 10, 128), source(202, 11, 256)];
        // News matches by stream/bank size/estimate; mixed_radio by container hash;
        // `speech` is excluded and a stream with no recording is skipped.
        let map = recordings(&sources, tracks.clone());
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&101), Some(&0));
        assert_eq!(map.get(&202), Some(&1));
        // Two tracks claiming the same entry hash drop that hash.
        let mut duplicated = tracks.clone();
        duplicated.push(news(4, "31", 60.04, 60.0, 128));
        let conflict = recordings(&sources, duplicated);
        assert_eq!(conflict.len(), 1);
        assert_eq!(conflict.get(&202), Some(&1));
        // A recording whose duration is off by more than 70ms is rejected.
        sources[1].duration_ms += 500;
        let changed = recordings(&sources, tracks);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed.get(&101), Some(&0));
    }

    #[test]
    fn recordings_json_requires_matching_revision_and_tracks() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-recordings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recordings.v1.json");
        let mut tracks = HashMap::new();
        tracks.insert(5, Track { id: "audio_a".into(), duration: 12.04 });
        tracks.insert(6, Track { id: "audio_b".into(), duration: 30.04 });
        tracks.insert(7, Track { id: "audio_c".into(), duration: 20.04 });
        let valid = json!({
            "audio_revision": "rev",
            "recordings": [
                {"entry_hash": 111, "duration_ms": 12000, "audio_id": "audio_a"},
                {"entry_hash": 222, "duration_ms": 30000, "audio_id": "audio_b"}
            ]
        });
        std::fs::write(&path, valid.to_string()).unwrap();
        let map = read_recordings_json(&path, Some("rev"), &tracks).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&111), Some(&5));
        assert_eq!(map.get(&222), Some(&6));
        // Revision mismatch rejects the whole map; single bad rows are skipped instead
        // (an unknown audio id, a bad duration, a repeated track), and an entry hash
        // claimed by two tracks is dropped for both.
        assert!(read_recordings_json(&path, Some("other"), &tracks).is_none());
        assert!(read_recordings_json(&path, None, &tracks).is_none());
        let unknown = json!({"audio_revision": "rev", "recordings": [
            {"entry_hash": 1, "duration_ms": 12000, "audio_id": "missing"}]});
        std::fs::write(&path, unknown.to_string()).unwrap();
        assert!(read_recordings_json(&path, Some("rev"), &tracks).is_none());
        let mixed = json!({"audio_revision": "rev", "recordings": [
            {"entry_hash": 111, "duration_ms": 12000, "audio_id": "audio_a"},
            {"entry_hash": 1, "duration_ms": 12000, "audio_id": "missing"},
            {"entry_hash": 2, "duration_ms": 13000, "audio_id": "audio_b"}]});
        std::fs::write(&path, mixed.to_string()).unwrap();
        let map = read_recordings_json(&path, Some("rev"), &tracks).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&111), Some(&5));
        let duplicate = json!({"audio_revision": "rev", "recordings": [
            {"entry_hash": 1, "duration_ms": 12000, "audio_id": "audio_a"},
            {"entry_hash": 1, "duration_ms": 30000, "audio_id": "audio_b"},
            {"entry_hash": 222, "duration_ms": 20000, "audio_id": "audio_c"}]});
        std::fs::write(&path, duplicate.to_string()).unwrap();
        let map = read_recordings_json(&path, Some("rev"), &tracks).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&222), Some(&7));
        let bad_duration = json!({"audio_revision": "rev", "recordings": [
            {"entry_hash": 1, "duration_ms": 13000, "audio_id": "audio_a"}]});
        std::fs::write(&path, bad_duration.to_string()).unwrap();
        assert!(read_recordings_json(&path, Some("rev"), &tracks).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
