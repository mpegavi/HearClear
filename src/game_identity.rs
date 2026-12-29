//! 游戏音频身份索引：从字幕库的 track 元数据找出「游戏里的声音」对应哪条字幕 track。
//!
//! 字幕库（上游 GameSub / LocalizationPlus 格式）在 `tracks.info` 里带着游戏音频的
//! 身份信息：`stream_id`、`container_hash`、`wave_hash`、`voice_hashes`、`wave_references`、
//! `game_recording` 等；`audio_id` 本身也常是 `audio_<bank>_<wave>`。这里把这些值整理成
//! 几张查找表，供以后从游戏读取播放状态时按身份直接找到字幕。冲突的身份不强行指定
//! 任何一条 track（返回 `None`），交给调用方回退到音频指纹。

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use serde_json::Value;

/// 游戏里读到的 stream/wave 低 29 位才是 stream 号（高 3 位是标志位），
/// 和字幕库元数据里的 stream_id 一样都按这个掩码对齐。
const STREAM_MASK: u32 = 0x1fff_ffff;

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
/// 警频库的 id 带来源前缀（如 `central_approx_v1:audio_f2ee000_000194e5`），
/// `audio_` 前面允许是冒号结尾的前缀，照样按 bank/wave 建索引。
pub fn parse_audio_id(audio_id: &str) -> Option<(u64, u32)> {
    let rest = match audio_id.split_once("audio_") {
        Some((prefix, rest)) if prefix.is_empty() || prefix.ends_with(':') => rest,
        _ => return None,
    };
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
    /// 活动语音槽位里读到的两个声音身份哈希（NPC 字幕按「声音 + stream」定位）。
    pub voices: [u32; 2],
    /// 对白上下文哈希与序号（没有可用的 wave 时按「声音 + 上下文 + 序号」定位）。
    pub context: u32,
    pub take: u32,
    /// 这段语音的总时长（毫秒）；警频的 wave 会跨 bank 撞号，靠它区分同 wave 的多条。
    pub duration_ms: u32,
    pub elapsed: f64,
    /// 这条语音是否属于警频 scanner（没有 scanner 锚点时按参考实现全部接受）。
    pub police: bool,
    /// 距离玩家多远（米）；活动语音池兜底时为 0，per-ped 时用于优先显示附近的人。
    pub distance: f32,
    /// 说话人身份（per-ped 时由 ped 句柄折叠而来；活动语音池兜底时 0＝未知）。
    /// 只用来给同一场景里的不同路人编号，不参与识别。
    pub speaker: u32,
    /// 警频播报的来源：0＝不是警频，1＝调度报告句，2＝扫描器列表，3＝单发登记，
    /// 4＝活动语音池。语音池那一路最可能是环境警情（别的案子、巡逻闲聊）。
    pub police_source: u8,
}

/// 游戏电台站台表里的一个接收器（一台正在收电台的收音机：车里的、场景里的、
/// 场所音响……）。
///
/// 玩家电台槽位只覆盖车里那一台；站台表是游戏自己的「所有电台接收器」列表，
/// 每个接收器带着当前曲目的标识哈希和播放进度——场景里的收音机放什么，只能
/// 从这里读到。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StationSlot {
    /// 接收器的控制号（站台表里的键）。
    pub control: u32,
    /// 站台序号（查询曲目/进度的参数）。
    pub station: u32,
    /// 接收器活跃度（> 0 表示正在接收）。
    pub activity: f32,
    /// 当前曲目标识哈希（拿它去库里查是哪条录音）。
    pub track: u32,
    /// 已播秒数。
    pub position: f64,
    /// 总时长（秒）。
    pub duration: f64,
}

static STATIONS: std::sync::Mutex<Option<Arc<Vec<StationSlot>>>> = std::sync::Mutex::new(None);
/// 站台表最近一次读失败的原因（vtable 对不上 / 指针读不到 / count 异常等）。
/// 读成功时清空；诊断日志把它带上，免得只看到一句 `unavailable`。
static STATION_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// 站台表内容变化版本号（`publish_stations` 内容真的变了才加一），频道按它
/// 和探针快照版本一起缓存身份匹配结果。
static STATIONS_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 记录站台表读失败的原因（`None` = 已读成功，清掉旧原因）。
pub fn publish_station_failure(reason: Option<String>) {
    if let Ok(mut slot) = STATION_FAILURE.lock() {
        if *slot != reason {
            *slot = reason;
        }
    }
}

/// 站台表最近一次读失败的原因；读过就是 `None`。
pub fn station_failure() -> Option<String> {
    STATION_FAILURE.lock().ok().and_then(|slot| slot.clone())
}

/// 游戏数据探针（脚本线程）写入最近一次读到的电台接收器表。
/// `None` 表示还没读到（或这张表读不到）。
pub fn publish_stations(stations: Option<Vec<StationSlot>>) {
    if let Ok(mut slot) = STATIONS.lock() {
        let changed = slot.as_deref().map(Vec::as_slice) != stations.as_deref();
        if changed {
            *slot = stations.map(Arc::new);
            STATIONS_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// 站台表内容版本号（内容变了才递增）。
pub fn stations_version() -> u64 {
    STATIONS_VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

/// 电台站台表最近一次读到的结果（`None` = 还没读到 / 读不到）。
///
/// 返回 `Arc`：电台/音乐频道每个音频包（约 25 ms）都要取一次，clone 整个
/// Vec 太浪费，换 Arc 只加一次引用计数。
pub fn stations() -> Option<Arc<Vec<StationSlot>>> {
    STATIONS.lock().ok().and_then(|slot| slot.clone())
}

/// 游戏音频探针读到的电台/音乐播放状态。
#[derive(Clone, Debug, PartialEq)]
pub struct GameRadioState {
    pub entry_hash: u32,
    pub stream_hash: u32,
    /// 当前站台序号（电台元数据 `+0x08`），诊断日志用。
    pub station: u32,
    pub position: f64,
    pub duration: f64,
    /// 播放条目对象（slot+0x2F8）最前面的几个 32 位字段。录音哈希（音乐）在 +0x08；
    /// 电台节目（台标/口播/广告/新闻）的哈希在库里对不上时，这几个字段里往往还带着
    /// 能对上的 waveform/stream 身份（参考实现同样会扫这些字段）。
    pub entry_words: [u32; 8],
}

/// 音频引擎活动音源池里的一个正在播的音源（LeonidaCue live source pool）。
///
/// 比声音池更底层：每个活跃节点带着当前流的低 29 位 stream 号与播放进度，
/// 能补站台表 / 声音池之外的场所音乐、DJ 插播等非站台音源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSource {
    pub stream: u32,
    pub elapsed_ms: u32,
}

/// 音频引擎里一个正在播的 sound（声音池里的一个槽位）。
///
/// 电台槽位只覆盖「玩家电台」——车里电台放的歌和节目。场景里的收音机、场所
/// 音响、叠在歌上的 DJ 插播都不是电台槽位条目，只有在声音池里能看见它们。
/// 拿到这些 sound 的身份哈希后，可以拿它们去库里查是哪条录音。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveSound {
    /// 声音的波形哈希（库里的 wave / stream / 名称哈希都可能对上它）。
    pub wave: u32,
    /// 声音容器的哈希（和语音那边读到的 container 同一套）。
    pub container: u32,
    /// 已经播了多久（毫秒）。
    pub elapsed_ms: u32,
    /// 这段声音的总时长（毫秒）。
    pub duration_ms: u32,
}

/// 探针的锚点健康度：解出来几个、音频锚点是否可用。
///
/// 「没字幕」有两种完全不同的原因：探针没工作（锚点没对上）和库里没有这条
/// 录音。把锚点状态放进会话头，用户一眼就能分清这两种情况。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProbeHealth {
    /// 解出来的锚点数。
    pub resolved: usize,
    /// 认识的锚点总数。
    pub total: usize,
    /// 电台锚点（槽位、时钟）是否可用。
    pub radio: bool,
    /// 语音锚点是否可用。
    pub speech: bool,
    /// 通缉星级（引擎侧）是否可用。
    pub wanted: bool,
}

/// 警频接收器可听性（参考 LeonidaSub `engine/police/receiver.rs`）。
///
/// 0 星时「自动」模式据此判断一条警频是不是玩家真的听得到的：所乘车辆的
/// 警用前台声音、或附近车辆/行人的空间接收器在有效监听距离内才算可听。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PoliceReceiver {
    /// 没读到，或接收器锚点缺失 / 读取失败。
    #[default]
    Unavailable,
    /// 前台声音确认来自玩家所乘车辆（`vehicle_fe`）。
    Frontend,
    /// 附近车辆或行人的空间接收器（`vehicle_pos` / `ped_pos`）。
    Positional,
    /// 有混音绑定，但没有符合条件的接收器。
    Silent,
}

impl PoliceReceiver {
    pub fn label(self) -> &'static str {
        match self {
            Self::Frontend => "fe",
            Self::Positional => "pos",
            Self::Silent => "none",
            Self::Unavailable => "unavailable",
        }
    }

    /// 玩家此刻听得到警频吗（`auto` 模式下无星时用来放行）。
    pub fn audible(self) -> bool {
        matches!(self, Self::Frontend | Self::Positional)
    }
}

/// 探针一次轮询的完整结果；`updated` 为 `None` 表示还没读到。
#[derive(Clone, Debug, Default)]
pub struct GameAudioSnapshot {
    pub updated: Option<std::time::Instant>,
    pub speeches: Vec<GameSpeech>,
    pub radio: Option<GameRadioState>,
    /// 探针确认电台/音乐当前没有在播放（关电台、切台重调中或静音）。
    pub radio_off: bool,
    /// 音频引擎里正在播的声音（不含玩家电台槽位里那一条）。
    pub sounds: Vec<ActiveSound>,
    /// 警频接收器可听性（0 星 Auto 模式用）。
    pub police_receiver: PoliceReceiver,
    /// 玩家自己那辆车上的电台是否在播（前台或空间声源都算）：0 星时只放行它，
    /// 附近行人/别的车上的警用电台属于「别人的对话」。
    pub police_own_car: bool,
    /// 活动音源池里正在播的音源（stream 低 29 位 + 播放进度）。
    pub live_sources: Vec<LiveSource>,
    /// 游戏原生剧情字幕当前在屏行数（0–4，读不到为 0）。
    pub native_subtitles: u8,
    /// 游戏处于暂停 / 加载 / 过场 / 死亡等应挂起字幕的状态。
    pub game_suspended: bool,
    /// 锚点健康度。
    pub health: ProbeHealth,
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
    by_voice_stream: HashMap<(u32, u32), Option<i64>>,
    by_voice_ctx_take: HashMap<(u32, u32, u16), Option<i64>>,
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
        Self::build_with_canonical(rows, &HashMap::new())
    }

    /// 同 `build`，但先把每个 track 折叠到它的规范代表（警频统一库的
    /// `reference_sources` 多个变体共用同一个 audio_id）：这样同一录音的多个
    /// 变体不会把自己算成「身份冲突」，wave/stream 查找能落到代表行。
    pub fn build_with_canonical<I>(rows: I, canonical: &HashMap<i64, i64>) -> Self
    where
        I: IntoIterator<Item = (i64, String, String)>,
    {
        let mut index = Self::default();
        for (track, audio_id, info) in rows {
            let track = canonical.get(&track).copied().unwrap_or(track);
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
        let context = value.get("context_hash").and_then(as_hex_u32);
        let take = value
            .get("take")
            .and_then(Value::as_u64)
            .and_then(|take| u16::try_from(take).ok())
            .filter(|take| *take != 0);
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
                    if let Some(stream) = stream_id {
                        // 游戏里读到的 wave 带标志位，按掩码对齐库里的 stream 号。
                        insert_unique(
                            &mut self.by_voice_stream,
                            (hash, stream & STREAM_MASK),
                            track,
                        );
                    }
                    if let (Some(context), Some(take)) = (context, take) {
                        insert_unique(&mut self.by_voice_ctx_take, (hash, context, take), track);
                    }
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
        // 电台库把波形名放在 tracks.info 顶层（wave_references 里没有）。
        if let Some(name) = value
            .get("resolved_wave_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            insert_unique(&mut self.by_name, joaat(name), track);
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

    /// 这个库里登记过的全部 `game_recording.hash` 键（音乐库用它锚定歌曲录音）。
    pub fn recording_hashes(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_recording_hash.keys().copied()
    }

    pub fn sound_hash(&self, hash: u32) -> Option<i64> {
        lookup(&self.by_sound_hash, &hash)
    }

    pub fn wave_name(&self, name: &str) -> Option<i64> {
        lookup(&self.by_name, &joaat(name))
    }

    /// 按一个 32 位哈希值尝试所有可能的身份命名空间（录音 hash、sound hash、wave、
    /// stream、wave 名）。电台槽位里拿到的数可能属于其中任意一种。
    /// 只按「录音哈希」查（音乐库的 `game_recording.hash`、电台库 `audio.rpf` 的
    /// entry hash）：命中就说明就是这条录音本身，是最强的一种身份。
    pub fn lookup_recording_hash(&self, value: u32) -> Option<i64> {
        if value == 0 || value == u32::MAX {
            return None;
        }
        lookup(&self.by_recording_hash, &value)
    }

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

    /// 语音音效的身份：优先 container+stream、声音哈希+stream（NPC 库靠这个），
    /// 没有可用 wave 时再按「声音 + 上下文 + 序号」兜底。
    ///
    /// 游戏里读到的 wave 带标志位，要和库里的 stream_id 一样按 `STREAM_MASK` 对齐。
    pub fn speech_track(
        &self,
        container: u32,
        wave: u32,
        voices: [u32; 2],
        context: u32,
        take: u32,
        require_voice: bool,
    ) -> Option<i64> {
        let valid = |value: u32| value != 0 && value != u32::MAX;
        if valid(wave) {
            let stream = wave & STREAM_MASK;
            let mut hits: Vec<i64> = Vec::new();
            let mut push = |track: Option<i64>| {
                if let Some(track) = track {
                    if !hits.contains(&track) {
                        hits.push(track);
                    }
                }
            };
            push(lookup(&self.by_container_stream, &(container, stream)));
            for voice in voices.into_iter().filter(|voice| valid(*voice)) {
                push(lookup(&self.by_voice_stream, &(voice, stream)));
            }
            if hits.len() == 1 {
                return Some(hits[0]);
            }
            if hits.len() > 1 {
                return None;
            }
            // 组合键没有命中时，先拿完整 wave 编号查唯一名称哈希（上游
            // `by_unique_name_joaat`）：有唯一名称时即使带了声优也认。
            if let Some(track) = lookup(&self.by_name, &wave) {
                return Some(track);
            }
            // 探针给了声音哈希却一条都没对上：说明不是这家人的录音，别再拿
            // 单独 stream 去乱认（stream 号在不同 bank 之间会重复）。
            // 只有路人库这样要求：警频的说话人字段不是身份键。
            if require_voice && voices.into_iter().any(valid) {
                return None;
            }
            return lookup(&self.by_container_stream, &(container, wave))
                .or_else(|| lookup(&self.by_bank_wave, &(u64::from(container), wave)))
                .or_else(|| lookup(&self.by_wave, &wave))
                .or_else(|| lookup(&self.by_wave, &stream));
        }
        let take = u16::try_from(take).ok().filter(|take| *take != 0)?;
        if !valid(context) {
            return None;
        }
        let mut hits: Vec<i64> = voices
            .into_iter()
            .filter(|voice| valid(*voice))
            .filter_map(|voice| lookup(&self.by_voice_ctx_take, &(voice, context, take)))
            .collect();
        hits.sort_unstable();
        hits.dedup();
        (hits.len() == 1).then_some(hits[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stations_round_trip_and_can_be_cleared() {
        assert!(stations().is_none());
        let slot = StationSlot {
            control: 3,
            station: 0x1234,
            activity: 0.5,
            track: 0x026d_8d3c,
            position: 12.5,
            duration: 36.6,
        };
        publish_stations(Some(vec![slot]));
        assert_eq!(stations().map(|list| (*list).clone()), Some(vec![slot]));
        publish_stations(Some(Vec::new()));
        assert_eq!(stations().map(|list| list.len()), Some(0));
        publish_stations(None);
        assert!(stations().is_none());
    }

    #[test]
    fn station_failure_reason_is_kept_until_cleared() {
        publish_station_failure(Some("vtable mismatch".into()));
        assert_eq!(station_failure().as_deref(), Some("vtable mismatch"));
        publish_station_failure(None);
        assert_eq!(station_failure(), None);
    }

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
        // 警频库的 id 带来源前缀，同样能拆出 bank/wave（否则警频身份索引是空的）。
        assert_eq!(
            parse_audio_id("central_approx_v1:audio_f2ee000_000194e5"),
            Some((0xf2ee000, 0x000194e5))
        );
        assert_eq!(
            parse_audio_id("officers_raw_v1:audio_f2ee000_000194e5_s2"),
            Some((0xf2ee000, 0x000194e5))
        );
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
        assert_eq!(
            index.speech_track(0x0f2ee000, 0x000194e5, [0, 0], 0, 0, false),
            Some(4)
        );
        assert_eq!(
            index.speech_track(0xdeadbeef, 0x000194e5, [0, 0], 0, 0, false),
            Some(4)
        );
        assert_eq!(index.speech_track(0, 0, [0, 0], 0, 0, false), None);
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

    /// NPC 库的真实字段形状：游戏里读到的 wave 高位带标志位，要靠
    /// 「声音哈希 + stream（掩码后）」定位；没有 wave 时按「声音 + 上下文 + 序号」。
    #[test]
    fn npc_speech_matches_voice_plus_masked_stream() {
        let info = r#"{
            "stream_id": "008ad557",
            "container_hash": "d373d29a",
            "context_hash": "edf87aed",
            "take": 2,
            "voice_hashes": ["1464f868"],
            "bank": "306966000"
        }"#;
        let index = GameIdentityIndex::build([(9, "audio_306966000_008ad557".to_owned(), info.to_owned())]);
        // 游戏里 wave 的高 3 位是标志位；container 是音效请求里的容器号，不等于 container_hash。
        let wave = 0x808a_d557;
        assert_eq!(wave & STREAM_MASK, 0x008a_d557);
        assert_eq!(
            index.speech_track(0x1443, wave, [0x1464f868, 0], 0xedf87aed, 2, true),
            Some(9)
        );
        // 没有可用 wave 时按声音 + 上下文 + 序号。
        assert_eq!(
            index.speech_track(0x1443, 0, [0x1464f868, 0], 0xedf87aed, 2, true),
            Some(9)
        );
        // 声音对不上时，路人库不再拿单独 stream 去乱认。
        assert_eq!(
            index.speech_track(0x1443, wave, [0x99999999, 0], 0xedf87aed, 2, true),
            None
        );
        // 警频不按声音判定，放宽成原来的 wave 兜底。
        assert_eq!(
            index.speech_track(0x1443, wave, [0x99999999, 0], 0xedf87aed, 2, false),
            Some(9)
        );
    }

    /// 组合键没命中时，完整 wave 编号查唯一名称哈希（上游 `by_unique_name_joaat`）：
    /// 即使带了声优、声优+stream 也没命中，唯一名称仍能认出来。
    #[test]
    fn npc_speech_falls_back_to_unique_wave_name_hash() {
        let name = "unique_bark_ped";
        let wave = joaat(name);
        let info = format!(r#"{{"resolved_wave_name":"{name}"}}"#);
        let index = GameIdentityIndex::build([(5, "bark_x".to_owned(), info)]);
        assert_eq!(
            index.speech_track(0x1443, wave, [0x11111111, 0], 0, 0, true),
            Some(5)
        );
        // 两条 track 共用同一个名称时算冲突，不认。
        let conflict = GameIdentityIndex::build([
            (
                5,
                "bark_a".to_owned(),
                format!(r#"{{"resolved_wave_name":"{name}"}}"#),
            ),
            (
                6,
                "bark_b".to_owned(),
                format!(r#"{{"resolved_wave_name":"{name}"}}"#),
            ),
        ]);
        assert_eq!(
            conflict.speech_track(0x1443, wave, [0x11111111, 0], 0, 0, true),
            None
        );
    }

    #[test]
    fn canonical_variants_share_one_identity() {
        let info = r#"{"stream_id":"0x00000010"}"#;
        let mut canonical = HashMap::new();
        canonical.insert(2, 1);
        let index = GameIdentityIndex::build_with_canonical(
            [
                (1, "officers_raw_v1:audio_a_00000010".to_owned(), info.to_owned()),
                (2, "officers_generic_candidate_v1:audio_a_00000010".to_owned(), info.to_owned()),
            ],
            &canonical,
        );
        // 两个变体折叠到同一个代表行，不再算冲突。
        assert_eq!(index.stream(0x10), Some(1));
        assert_eq!(index.wave(0x10), Some(1));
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
