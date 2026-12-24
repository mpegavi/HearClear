//! 游戏音频身份索引：从字幕库的 track 元数据找出「游戏里的声音」对应哪条字幕 track。
//!
//! 字幕库（上游 GameSub / LocalizationPlus 格式）在 `tracks.info` 里带着游戏音频的
//! 身份信息：`stream_id`、`container_hash`、`wave_hash`、`voice_hashes`、`wave_references`、
//! `game_recording` 等；`audio_id` 本身也常是 `audio_<bank>_<wave>`。这里把这些值整理成
//! 几张查找表，供以后从游戏读取播放状态时按身份直接找到字幕。冲突的身份不强行指定
//! 任何一条 track（返回 `None`），交给调用方回退到音频指纹。

use std::collections::HashMap;
use std::hash::Hash;

use serde_json::Value;

/// 一条身份键最多对应一条 track；出现第二条不同的 track 就把这一键标成冲突。
fn insert_unique<K: Eq + Hash>(map: &mut HashMap<K, Option<i64>>, key: K, track: i64) {
    map.entry(key)
        .and_modify(|slot| {
            if *slot != Some(track) {
                *slot = None;
            }
        })
        .or_insert(Some(track));
}

fn lookup<K: Eq + Hash>(map: &HashMap<K, Option<i64>>, key: &K) -> Option<i64> {
    map.get(key).copied().flatten()
}

fn parse_hex_u32(text: &str) -> Option<u32> {
    let trimmed = text.trim().trim_start_matches("0x").trim_start_matches("0X");
    (!trimmed.is_empty())
        .then(|| u32::from_str_radix(trimmed, 16).ok())
        .flatten()
}

fn parse_hex_u64(text: &str) -> Option<u64> {
    let trimmed = text.trim().trim_start_matches("0x").trim_start_matches("0X");
    (!trimmed.is_empty())
        .then(|| u64::from_str_radix(trimmed, 16).ok())
        .flatten()
}

fn as_hex_u32(value: &Value) -> Option<u32> {
    value.as_str().and_then(parse_hex_u32)
}

/// 音频 bank 标识：十六进制字符串；不是十六进制时按 GTA 的 joaat 文本哈希处理。
fn as_bank_key(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    parse_hex_u64(text).or_else(|| Some(u64::from(joaat(text))))
}

fn joaat(text: &str) -> u32 {
    let mut hash = 0u32;
    for byte in text.as_bytes() {
        hash = hash.wrapping_add(u32::from(*byte));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

/// `audio_<bank>_<wave>`（可带 `_s<数字>` 变体后缀）拆成 (bank, wave)。
pub fn parse_audio_id(audio_id: &str) -> Option<(u64, u32)> {
    let rest = audio_id.strip_prefix("audio_")?;
    let base = match rest.rsplit_once("_s") {
        Some((left, suffix))
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) =>
        {
            left
        }
        _ => rest,
    };
    let (bank, wave) = base.rsplit_once('_')?;
    if wave.len() != 8 {
        return None;
    }
    Some((
        u64::from_str_radix(bank, 16).ok()?,
        u32::from_str_radix(wave, 16).ok()?,
    ))
}

/// 游戏音频探针读到的一条正在播放的语音（NPC 对白或警频）。
#[derive(Clone, Debug, PartialEq)]
pub struct GameSpeech {
    pub container: u32,
    pub wave: u32,
    pub elapsed: f64,
    /// 这条语音是否属于警频 scanner（没有 scanner 锚点时按参考实现全部接受）。
    pub police: bool,
    /// 距离玩家多远（米）；活动语音池兜底时为 0，per-ped 时用于优先显示附近的人。
    pub distance: f32,
    /// 说话人身份（per-ped 时由 ped 句柄折叠而来；活动语音池兜底时 0＝未知）。
    /// 只用来给同一场景里的不同路人编号，不参与识别。
    pub speaker: u32,
}

/// 游戏音频探针读到的电台/音乐播放状态。
#[derive(Clone, Debug, PartialEq)]
pub struct GameRadioState {
    pub entry_hash: u32,
    pub stream_hash: u32,
    pub position: f64,
    pub duration: f64,
}

/// 探针一次轮询的完整结果；`updated` 为 `None` 表示还没读到。
#[derive(Clone, Debug, Default)]
pub struct GameAudioSnapshot {
    pub updated: Option<std::time::Instant>,
    pub speeches: Vec<GameSpeech>,
    pub radio: Option<GameRadioState>,
    /// 探针确认电台/音乐当前没有在播放（关电台、切台重调中或静音）。
    pub radio_off: bool,
}

impl GameAudioSnapshot {
    /// 探针超过这么久没更新就当作失效，让频道退回音频指纹识别。
    pub fn fresh(&self) -> bool {
        self.updated
            .is_some_and(|at| at.elapsed() <= std::time::Duration::from_millis(1500))
    }
}

#[derive(Debug, Default)]
pub struct GameIdentityIndex {
    tracks: usize,
    by_audio_id: HashMap<String, i64>,
    by_bank_wave: HashMap<(u64, u32), Option<i64>>,
    by_wave: HashMap<u32, Option<i64>>,
    by_bank_stream: HashMap<(u64, u32), Option<i64>>,
    by_stream: HashMap<u32, Option<i64>>,
    by_container_stream: HashMap<(u32, u32), Option<i64>>,
    by_voice_hash: HashMap<u32, Option<i64>>,
    by_recording_hash: HashMap<u32, Option<i64>>,
    by_sound_hash: HashMap<u32, Option<i64>>,
    by_name: HashMap<u32, Option<i64>>,
}

impl GameIdentityIndex {
    /// `rows` 是 `(track 行号 n, audio_id, info JSON)`。
    pub fn build<I>(rows: I) -> Self
    where
        I: IntoIterator<Item = (i64, String, String)>,
    {
        let mut index = Self::default();
        for (track, audio_id, info) in rows {
            index.tracks += 1;
            if let Some((bank, wave)) = parse_audio_id(&audio_id) {
                insert_unique(&mut index.by_bank_wave, (bank, wave), track);
                insert_unique(&mut index.by_wave, wave, track);
            }
            if !audio_id.is_empty() {
                index.by_audio_id.entry(audio_id).or_insert(track);
            }
            if let Ok(value) = serde_json::from_str::<Value>(&info) {
                index.absorb(track, &value);
            }
        }
        index
    }

    fn absorb(&mut self, track: i64, value: &Value) {
        let stream_id = value.get("stream_id").and_then(as_hex_u32);
        let container = value.get("container_hash").and_then(as_hex_u32);
        let bank = value.get("bank").and_then(as_bank_key);
        if let (Some(bank), Some(stream)) = (bank, stream_id) {
            insert_unique(&mut self.by_bank_stream, (bank, stream), track);
        }
        if let (Some(container), Some(stream)) = (container, stream_id) {
            insert_unique(&mut self.by_container_stream, (container, stream), track);
        }
        if let Some(stream) = stream_id {
            insert_unique(&mut self.by_stream, stream, track);
        }
        if let Some(wave) = value.get("wave_hash").and_then(as_hex_u32) {
            insert_unique(&mut self.by_wave, wave, track);
        }
        if let Some(hashes) = value.get("voice_hashes").and_then(Value::as_array) {
            for hash in hashes {
                if let Some(hash) = hash.as_str().and_then(parse_hex_u32) {
                    insert_unique(&mut self.by_voice_hash, hash, track);
                }
            }
        }
        if let Some(waves) = value.get("wave_references").and_then(Value::as_array) {
            for wave in waves {
                let bank_hash = wave.get("bank_hash").and_then(as_hex_u32);
                let wave_hash = wave.get("wave_hash").and_then(as_hex_u32);
                if let Some(wave_hash) = wave_hash {
                    insert_unique(&mut self.by_wave, wave_hash, track);
                }
                if let (Some(bank), Some(wave_hash)) = (bank_hash, wave_hash) {
                    insert_unique(&mut self.by_bank_wave, (u64::from(bank), wave_hash), track);
                }
                if let Some(name) = wave.get("resolved_wave_name").and_then(Value::as_str) {
                    insert_unique(&mut self.by_name, joaat(name), track);
                }
            }
        }
        let group = value.get("game_recording").unwrap_or(value);
        if let Some(hash) = group.get("hash").and_then(as_hex_u32) {
            insert_unique(&mut self.by_recording_hash, hash, track);
        }
        if let Some(hash) = group.get("sound_hash").and_then(as_hex_u32) {
            insert_unique(&mut self.by_sound_hash, hash, track);
        }
        if let Some(streams) = group.get("streams").and_then(Value::as_array) {
            for pair in streams {
                let Some(items) = pair.as_array() else {
                    continue;
                };
                let (Some(bank), Some(stream)) = (
                    items.first().and_then(as_bank_key),
                    items.get(1).and_then(as_hex_u32),
                ) else {
                    continue;
                };
                insert_unique(&mut self.by_bank_stream, (bank, stream), track);
                insert_unique(&mut self.by_stream, stream, track);
            }
        }
        if let Some(waves) = group.get("waves").and_then(Value::as_array) {
            for wave in waves {
                let (container, wave_hash) = if let Some(items) = wave.as_array() {
                    (
                        items.first().and_then(as_hex_u32),
                        items.get(1).and_then(as_hex_u32),
                    )
                } else {
                    (
                        wave.get("container_hash").and_then(as_hex_u32),
                        wave.get("wave_hash").and_then(as_hex_u32),
                    )
                };
                if let Some(wave_hash) = wave_hash {
                    insert_unique(&mut self.by_wave, wave_hash, track);
                }
                if let (Some(container), Some(wave_hash)) = (container, wave_hash) {
                    insert_unique(&mut self.by_container_stream, (container, wave_hash), track);
                }
            }
        }
        if let Some(audio) = group.get("audio").and_then(Value::as_array) {
            for item in audio {
                let stream = item
                    .get("stream")
                    .and_then(as_hex_u32)
                    .or_else(|| item.get("stream_id").and_then(as_hex_u32));
                let bank = item.get("bank").and_then(as_bank_key);
                if let Some(stream) = stream {
                    insert_unique(&mut self.by_stream, stream, track);
                    if let Some(bank) = bank {
                        insert_unique(&mut self.by_bank_stream, (bank, stream), track);
                    }
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.tracks
    }

    pub fn is_empty(&self) -> bool {
        self.tracks == 0
    }

    pub fn audio_id(&self, audio_id: &str) -> Option<i64> {
        self.by_audio_id.get(audio_id).copied()
    }

    pub fn bank_wave(&self, bank: u64, wave: u32) -> Option<i64> {
        lookup(&self.by_bank_wave, &(bank, wave))
    }

    pub fn wave(&self, wave: u32) -> Option<i64> {
        lookup(&self.by_wave, &wave)
    }

    pub fn bank_stream(&self, bank: u64, stream: u32) -> Option<i64> {
        lookup(&self.by_bank_stream, &(bank, stream))
    }

    pub fn stream(&self, stream: u32) -> Option<i64> {
        lookup(&self.by_stream, &stream)
    }

    pub fn container_stream(&self, container: u32, stream: u32) -> Option<i64> {
        lookup(&self.by_container_stream, &(container, stream))
    }

    pub fn voice_hash(&self, hash: u32) -> Option<i64> {
        lookup(&self.by_voice_hash, &hash)
    }

    pub fn recording_hash(&self, hash: u32) -> Option<i64> {
        lookup(&self.by_recording_hash, &hash)
    }

    pub fn sound_hash(&self, hash: u32) -> Option<i64> {
        lookup(&self.by_sound_hash, &hash)
    }

    pub fn wave_name(&self, name: &str) -> Option<i64> {
        lookup(&self.by_name, &joaat(name))
    }

    /// 按一个 32 位哈希值尝试所有可能的身份命名空间（录音 hash、sound hash、wave、
    /// stream、wave 名）。电台槽位里拿到的数可能属于其中任意一种。
    pub fn lookup_any_u32(&self, value: u32) -> Option<i64> {
        if value == 0 || value == u32::MAX {
            return None;
        }
        lookup(&self.by_recording_hash, &value)
            .or_else(|| lookup(&self.by_sound_hash, &value))
            .or_else(|| lookup(&self.by_wave, &value))
            .or_else(|| lookup(&self.by_stream, &value))
            .or_else(|| lookup(&self.by_name, &value))
    }

    /// 语音音效的身份：优先 container+bank/wave，其次单独 wave。
    pub fn speech_track(&self, container: u32, wave: u32) -> Option<i64> {
        if wave == 0 || wave == u32::MAX {
            return None;
        }
        lookup(&self.by_container_stream, &(container, wave))
            .or_else(|| lookup(&self.by_bank_wave, &(u64::from(container), wave)))
            .or_else(|| lookup(&self.by_wave, &wave))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_ids_split_into_bank_and_wave() {
        assert_eq!(
            parse_audio_id("audio_f2ee000_000194e5"),
            Some((0xf2ee000, 0x000194e5))
        );
        assert_eq!(
            parse_audio_id("audio_68c21000_0978ff02"),
            Some((0x68c21000, 0x0978ff02))
        );
        assert_eq!(parse_audio_id("audio_abc_12"), None);
        assert_eq!(parse_audio_id("radio_1"), None);
    }

    #[test]
    fn variant_suffixes_are_ignored() {
        let index = GameIdentityIndex::build([(
            7,
            "audio_f2ee000_000194e5_s2".to_owned(),
            "{}".to_owned(),
        )]);
        assert_eq!(index.bank_wave(0xf2ee000, 0x000194e5), Some(7));
        assert_eq!(index.wave(0x000194e5), Some(7));
    }

    #[test]
    fn npc_metadata_maps_stream_container_and_voice() {
        let info = r#"{
            "stream_id": "0x000194e5",
            "container_hash": "0x0f2ee000",
            "voice_hashes": ["0x11111111", "0x22222222"]
        }"#;
        let index = GameIdentityIndex::build([(3, "audio_x".to_owned(), info.to_owned())]);
        assert_eq!(index.stream(0x000194e5), Some(3));
        assert_eq!(index.container_stream(0x0f2ee000, 0x000194e5), Some(3));
        assert_eq!(index.voice_hash(0x22222222), Some(3));
        assert_eq!(index.voice_hash(0x33333333), None);
    }

    #[test]
    fn radio_and_music_reference_fields_are_indexed() {
        let radio = r#"{
            "bank": "0x1234",
            "stream_id": "0x0000002a",
            "wave_references": [
                {"bank_hash": "0x00001234", "wave_hash": "0x0000002a"},
                {"wave_hash": "0x0000002b", "resolved_wave_name": "radio_show"}
            ]
        }"#;
        let music = r#"{
            "game_recording": {
                "hash": "0xaaaa0001",
                "sound_hash": "0xbbbb0002",
                "streams": [["0x5678", "0x00000044"]],
                "waves": [[ "0x0f2ee000", "0x000194e5" ]],
                "audio": [{"bank": "0x1234", "stream": "0x00000033"}]
            }
        }"#;
        let index = GameIdentityIndex::build([
            (1, "radio_1".to_owned(), radio.to_owned()),
            (2, "music_1".to_owned(), music.to_owned()),
        ]);
        assert_eq!(index.bank_stream(0x1234, 0x2a), Some(1));
        assert_eq!(index.bank_stream(0x5678, 0x44), Some(2));
        assert_eq!(index.wave(0x2b), Some(1));
        assert_eq!(index.wave_name("radio_show"), Some(1));
        assert_eq!(index.recording_hash(0xaaaa0001), Some(2));
        assert_eq!(index.sound_hash(0xbbbb0002), Some(2));
        assert_eq!(index.container_stream(0x0f2ee000, 0x000194e5), Some(2));
        assert_eq!(index.stream(0x33), Some(2));
    }

    #[test]
    fn probe_lookups_prefer_specific_identity() {
        let info = r#"{"stream_id":"0x00000010","container_hash":"0x0f2ee000"}"#;
        let index = GameIdentityIndex::build([(
            4,
            "audio_f2ee000_000194e5".to_owned(),
            info.to_owned(),
        )]);
        assert_eq!(index.lookup_any_u32(0x000194e5), Some(4));
        assert_eq!(index.lookup_any_u32(0x10), Some(4));
        assert_eq!(index.lookup_any_u32(0), None);
        assert_eq!(index.lookup_any_u32(u32::MAX), None);
        assert_eq!(index.speech_track(0x0f2ee000, 0x000194e5), Some(4));
        assert_eq!(index.speech_track(0xdeadbeef, 0x000194e5), Some(4));
        assert_eq!(index.speech_track(0, 0), None);
    }

    #[test]
    fn fresh_snapshot_expires_without_updates() {
        let mut snapshot = GameAudioSnapshot::default();
        assert!(!snapshot.fresh());
        snapshot.updated = Some(std::time::Instant::now());
        assert!(snapshot.fresh());
        snapshot.updated = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        assert!(!snapshot.fresh());
    }

    #[test]
    fn conflicting_identities_resolve_to_none() {
        let info = r#"{"stream_id":"0x00000010"}"#;
        let index = GameIdentityIndex::build([
            (1, "a".to_owned(), info.to_owned()),
            (2, "b".to_owned(), info.to_owned()),
            (3, "c".to_owned(), info.to_owned()),
        ]);
        assert_eq!(index.stream(0x10), None);
        // 同一个 track 重复出现不算冲突。
        let same = GameIdentityIndex::build([
            (1, "a".to_owned(), info.to_owned()),
            (1, "a".to_owned(), info.to_owned()),
        ]);
        assert_eq!(same.stream(0x10), Some(1));
    }
}
