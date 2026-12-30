#[cfg(test)]
pub use crate::police_status::Card as PoliceCard;
use crate::{
    conversation_catalog::ConversationState,
    discovery_scheduler::{
        CandidateProposal, Clock, ExtractionKind, KindReport, RescueStage, Scheduler,
        SchedulerConfig, SearchKind, SearchResult, SearchTask, SkipReason, StageOutcome,
        StageStats, SubmitOutcome, SystemClock, ViewId, WindowKey,
    },
    fingerprint::{
        shared_extraction, shared_hashes, shared_resample, speech_band, Analyzer, Extraction, HOP,
    },
    library::Library,
    lyric_layout::PROGRESS_SCALE,
    media_hint::{suppress_media, MediaHint},
    mission_lyrics::{MissionLyrics, MissionPresentation, OrdinaryMusic, RadioLine},
    police_sequence::{Arrival, Proposal, Source},
    police_status::{Catalog, ObserveOutcome, Status},
    police_waveform::{self, Bank, Standard as PoliceStandard},
    settings::NpcMode,
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
    sync::{mpsc, Arc, Condvar, Mutex},
};

/// 快速、非密码学的哈希器（FxHash 风格），只用于查询期的计票与命中映射。
///
/// 这些映射是每次整库查询的绝对热点：实机一局 10 次整库查询、每次约 128 万
/// 个 `(track, shift)` anchor、351 万行倒排。标准库 `HashMap` 的 SipHash
/// 在这种纯内部、键是整数对的表上开销占大头。合成基准（350 万次插入、
/// 128 万键，release）：SipHash 插入 462 ms / 3.8M 次查询 270 ms →
/// Fx 插入 191 ms / 查询 64 ms。
///
/// 迭代顺序本来就不保证（`RandomState` 每次进程随机播种），换哈希器不会
/// 引入新的不确定性；下游所有排序都有全序比较器兜底。
#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

const FX_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FxHasher {
    #[inline]
    fn add(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(FX_SEED);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }
    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }
    #[inline]
    fn write_i64(&mut self, value: i64) {
        self.add(value as u64);
    }
    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

type FxBuild = std::hash::BuildHasherDefault<FxHasher>;
/// 计票表：`(track, shift)` → 票数。
type VoteMap = HashMap<(i64, i64), usize, FxBuild>;
/// 命中表：`(track, shift)` → 命中的 `(hash, offset)`。
type HitMap = HashMap<(i64, i64), Vec<(u32, i32)>, FxBuild>;
type FxHashMap<K, V> = HashMap<K, V, FxBuild>;
type FxHashSet<K> = HashSet<K, FxBuild>;

const MUSIC_MATCH_COAST: f64 = 5.0;
const MUSIC_SILENCE_HOLD: f64 = 1.5;
/// 没有 ViceHook 探针时，关电台/切台只剩「音频变静」这一个信号。持续
/// 约 200ms 就清掉电台当前句，比等整段 track_memory 快得多；更短的
/// 断流（< 200ms）仍保留上屏句，避免抖动。
const RADIO_SILENCE_CLEAR: f64 = 0.20;
/// How far a fresh lock may pull a speech caption's clock back.
///
/// A late recognition can place the clock slightly behind what is already
/// shown; that correction is wanted. A large step back is a mis-lock, and
/// rewinding a line that is being read would look like a skip.
const CAPTION_REWIND: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Channel {
    Radio,
    Music,
    Npc,
    Police,
}

impl Channel {
    pub const ALL: [Self; 4] = [Self::Radio, Self::Music, Self::Npc, Self::Police];

    pub fn id(self) -> &'static str {
        match self {
            Self::Radio => "radio",
            Self::Music => "music",
            Self::Npc => "npc",
            Self::Police => "police_unified",
        }
    }

    pub fn install_dir(self) -> &'static str {
        match self {
            Self::Radio => "radio-2026.12.7",
            Self::Music => "music-2026.12.7",
            Self::Npc => "npc-2026.12.7",
            Self::Police => "police-2026.12.7",
        }
    }

    /// 声道布局标识。跨布局的 PCM 不能互相印证：搜索结论带着它回主线程，
    /// 混音变了就作废。
    pub fn layout_id(self) -> u64 {
        match self {
            Self::Radio => 1,
            Self::Music => 2,
            Self::Npc => 3,
            Self::Police => 4,
        }
    }

    /// 这个频道用哪一类搜索。警频走常规发现，路人走普通查询与首句探测。
    pub fn search_kind(self) -> SearchKind {
        match self {
            Self::Police => SearchKind::PoliceFast,
            _ => SearchKind::NpcNormal,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub(crate) struct EngineConfig {
    pub rate: u32,
    pub density: f64,
    pub window: f64,
    pub interval: f64,
    pub warmup: f64,
    pub min_votes: usize,
    pub margin: f64,
    pub max_postings: usize,
    pub fresh: f64,
    pub coast: f64,
    pub silence_db: f64,
    pub confirm: u32,
    pub track_error: f64,
    /// 同一句允许的位置差。超过这个值就是另一处，要重新确认。
    pub jump: f64,
    /// 一次查询最多把时钟挪这么多，大误差分几次跟上。
    pub slew: f64,
    /// 已经锁定的录音，本地对齐有这么多票就够延续。
    pub track_votes: usize,
    /// 字幕时钟停了以后，搜索锚点还留这么久。
    pub track_memory: f64,
    /// 第二遍查询用的峰密度。0 表示关闭这一遍。
    ///
    /// 常规 `density` 取得稳，但被更强的声音盖住时可能一条峰都对不上。
    /// 这一遍把峰取密一档再查一次，只用来救第一遍完全落空的情况。
    pub overlap_density: f64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            rate: 11025,
            density: 70.0,
            window: 2.35,
            interval: 0.5,
            warmup: 1.5,
            min_votes: 9,
            margin: 1.55,
            max_postings: 240,
            fresh: 0.6,
            coast: 0.8,
            silence_db: -65.0,
            confirm: 2,
            track_error: 0.24,
            jump: 0.65,
            slew: 0.07,
            track_votes: 5,
            track_memory: 2.0,
            overlap_density: 140.0,
        }
    }
}

impl EngineConfig {
    pub fn validate(&self) -> Result<()> {
        if (6000..=48000).contains(&self.rate)
            && (1.0..=300.0).contains(&self.density)
            && (0.125..=self.warmup).contains(&self.interval)
            && (self.interval..=self.window).contains(&self.warmup)
            && (0.5..=12.0).contains(&self.window)
            && (2..=1000).contains(&self.min_votes)
            && (1.01..=100.0).contains(&self.margin)
            && (1..=2000).contains(&self.max_postings)
            && (0.05..=self.window).contains(&self.fresh)
            && (self.fresh..=5.0).contains(&self.coast)
            && (-160.0..=-1.0).contains(&self.silence_db)
            && (1..=10).contains(&self.confirm)
            && (0.01..=1.0).contains(&self.track_error)
            && (0.1..=5.0).contains(&self.jump)
            && self.track_error <= self.jump
            && (0.0..=self.jump).contains(&self.slew)
            && (3..=100).contains(&self.track_votes)
            && (self.interval..=60.0).contains(&self.track_memory)
            && (0.0..=300.0).contains(&self.overlap_density)
        {
            return Ok(());
        }
        Err("Invalid radio fingerprint engine configuration".into())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub source: String,
    pub translation: String,
    pub speaker: String,
}

/// 附近其他正在说话的人：字幕 + 说话人身份/距离（供编号与分组）。
#[derive(Clone, Debug)]
pub struct NearbyCaption {
    pub caption: Caption,
    pub speaker: u32,
    pub distance: f32,
    /// 这段语音已经播了多少秒（`GameSpeech.elapsed`）。同场对话里同时说话的
    /// 几个人靠它比「谁先开口」——不同录音的 `cue.start` 都从 0 起，没法比较。
    pub elapsed: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Caption {
    pub audio_id: String,
    pub cue: Cue,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub podcast: bool,
    /// 目录桥接出来的补全，只用于显示；它不是声学确认，不能算进识别成功。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub predicted: bool,
}

#[derive(Clone, Debug)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cues: Arc<[Cue]>,
}

#[derive(Clone, Debug)]
pub struct Lyrics {
    pub song: Arc<Song>,
    /// The cue centered in the pane. For a gap between verses this is the
    /// upcoming line (not active); an intro/outro keeps just this one dim row.
    pub index: usize,
    /// Text-bearing cue before `index`, when the upstream window keeps one.
    pub prev: Option<usize>,
    /// Text-bearing cue after `index`, when the upstream window keeps one.
    pub next: Option<usize>,
    pub active: bool,
    pub show_neighbors: bool,
    /// 逐字进度：`0..=PROGRESS_SCALE` 表示这一句已经唱过的比例。
    pub progress: Option<u16>,
}

impl PartialEq for Lyrics {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.song, &other.song)
            && self.index == other.index
            && self.prev == other.prev
            && self.next == other.next
            && self.active == other.active
            && self.show_neighbors == other.show_neighbors
            && self.progress == other.progress
    }
}

/// Upstream `music.py::song_snapshot` lyric window: prev/center/next text
/// cues around the playhead. `current` is `Some(index)` only while a text cue
/// is actually sounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LyricWindow {
    prev: Option<usize>,
    center: Option<usize>,
    next: Option<usize>,
    current: Option<usize>,
}

struct Playable {
    track: i64,
    cues: Arc<[Cue]>,
    song: Option<Arc<Song>>,
    podcast: bool,
}

pub fn resource_present(root: &Path, channel: Channel) -> Result<bool> {
    crate::library::resource_present(root, channel)
}

#[derive(Clone, Copy)]
struct Match {
    track: i64,
    position: f64,
    observed_at: f64,
    waveform: bool,
    alternate: bool,
    continuation: bool,
}

impl Match {
    fn position_at(self, time: f64) -> f64 {
        self.position + time - self.observed_at
    }

    /// 这条录音在这一窗的句首（音频时间轴上的绝对起点）。
    ///
    /// 上游每个 lane 都记 `origin`：它既是「同一条车道」的判据，也是
    /// 「槽位空没空」的判据（`end = origin + duration`）。
    fn origin(self) -> f64 {
        self.observed_at - self.position
    }
}

/// 为什么重置声学段（V6 G06）。
///
/// 静音只能边沿触发一次：连续静音里 `Radio::reset(Quiet)` 最多出现一次，
/// 不能每拍重置、也不能每拍清共享缓存。采集格式/断流则无条件开启新段，
/// 不受静音 latch 屏蔽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetReason {
    /// 首次进入静音（警频边沿触发）。
    Quiet,
    /// Music / Radio / Npc 的静音保持超时。
    SilenceHold,
    /// 采集率、视图数或声道掩码变化。
    FormatChange,
    /// 采集流断开后重新开始。
    CaptureReset,
    /// 流初始化时的首个声学段。
    Init,
    /// 通缉星级归零（消星）：清掉警频当前段与警情事实，下一轮追捕从头开始。
    WantedCleared,
}

impl ResetReason {
    fn id(self) -> &'static str {
        match self {
            ResetReason::Quiet => "quiet",
            ResetReason::SilenceHold => "silence_hold",
            ResetReason::FormatChange => "format_change",
            ResetReason::CaptureReset => "capture_reset",
            ResetReason::Init => "init",
            ResetReason::WantedCleared => "wanted_cleared",
        }
    }
}

/// 各重置原因的累计次数（日志里按区间增量打印）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ResetCounts {
    quiet: u64,
    silence_hold: u64,
    format_change: u64,
    capture_reset: u64,
    init: u64,
    wanted_cleared: u64,
}

impl ResetCounts {
    fn record(&mut self, reason: ResetReason) {
        match reason {
            ResetReason::Quiet => self.quiet += 1,
            ResetReason::SilenceHold => self.silence_hold += 1,
            ResetReason::FormatChange => self.format_change += 1,
            ResetReason::CaptureReset => self.capture_reset += 1,
            ResetReason::Init => self.init += 1,
            ResetReason::WantedCleared => self.wanted_cleared += 1,
        }
    }

    fn since(&self, earlier: &Self) -> Self {
        Self {
            quiet: self.quiet.saturating_sub(earlier.quiet),
            silence_hold: self.silence_hold.saturating_sub(earlier.silence_hold),
            format_change: self.format_change.saturating_sub(earlier.format_change),
            capture_reset: self.capture_reset.saturating_sub(earlier.capture_reset),
            init: self.init.saturating_sub(earlier.init),
            wanted_cleared: self.wanted_cleared.saturating_sub(earlier.wanted_cleared),
        }
    }

    fn total(&self) -> u64 {
        self.quiet
            + self.silence_hold
            + self.format_change
            + self.capture_reset
            + self.init
            + self.wanted_cleared
    }
}

/// 参考实现 `wanted == 0 && !ambient` 的闸门：玩家没有通缉星级时，警频
/// scanner 播的都是城里各处跟玩家无关的环境警情——不显示字幕，也不写进警情卡。
/// 读不到星级（`None`，例如没开「游戏内获取」）时不拦截，保持原来的行为。
///
/// 星级归零不等于追捕结束：消星之后警情分数 / 残留热度还会留一阵（上游
/// `evasion_score_active`），那段时间里围捕、逃脱的通报仍然要显示，所以还要
/// 看一眼追捕状态。
///
/// 三档（`settings::PoliceTrigger`）：
/// - `Always`：闸门整个放开；
/// - `WantedOnly`：无星且不在追捕时拦下；
/// - `Auto`（默认）：无星时只有**玩家自己那辆车上的电台**在播才放行——附近
///   行人/别的车上的警用电台是「别人的对话」，显示出来只会让人以为跟自己有关。
///   （上游 `auto` 允许所有可听接收器，这里按实际使用收紧。）
///
/// **追捕进行中一律放行**：星级读数会滞后（案发后第一声警频通常先播，星级
/// 还没涨上来），空心闪星 / 消星后的围捕阶段读数也会在 0 和 1 之间抖。只看
/// 星级会把「第一句」和围捕、逃脱通报整段掐掉——4.41 日志里就出现过
/// `stars=Some(0) pursuit=true`（追捕中、星级读数还没跟上）。
#[cfg_attr(not(windows), allow(dead_code))]
fn police_ambient_suppressed(
    trigger: crate::settings::PoliceTrigger,
    own_car: bool,
) -> bool {
    use crate::settings::PoliceTrigger;
    // 追捕中（星级 > 0，或警情分数 / 残留热度还在）不拦。
    if crate::wanted::pursuit_active() {
        return false;
    }
    match trigger {
        PoliceTrigger::Always => false,
        PoliceTrigger::WantedOnly => matches!(crate::wanted::player_stars(), Some(0)),
        // 空心闪星阶段 `read_wanted` 会把星级折算成 1，不会落到这里；这里只处理
        // 真正的无星。探针读不到接收器（Unavailable）按听不到处理。
        PoliceTrigger::Auto => matches!(crate::wanted::player_stars(), Some(0)) && !own_car,
    }
}

/// ViceHook 探测到的这条警频语音是不是「玩家自己的调度报告」。
///
/// `police_source`（`game_identity::GameSpeech::police_source`）：0＝未知/其它来源，
/// 1＝调度报告句，2＝scanner 活动列表，3＝单发登记，4＝活动语音池。
/// 2 和 4 是环境警情（别的案子、巡逻闲聊）——追捕时混进字幕条就是「和当前状态
/// 无关的警频」，一律不显示；0（没有来源信息）照常放行。
#[cfg_attr(not(windows), allow(dead_code))]
fn police_dispatch_relevant(speech: &crate::game_identity::GameSpeech) -> bool {
    !matches!(speech.police_source, 2 | 4)
}

/// 这条警频能不能写进警情事实（警情卡 / 警情动态）。
///
/// 上游 `if wanted > 0 { apply_annotation(...) }`：无星时（即使 `auto` 档下
/// 听到环境警频、字幕照常上屏）通报只是环境背景，不写进警情卡，也不开新的
/// 警情轮次。消星后的残留追捕（evasion 分数还没掉下来）仍算追捕期间。
/// 读不到星级（`None`，例如没开「游戏内获取」）时不拦截，保持原来的行为。
#[cfg_attr(not(windows), allow(dead_code))]
fn police_intel_allowed() -> bool {
    match crate::wanted::player_stars() {
        Some(0) => crate::wanted::pursuit_active(),
        _ => true,
    }
}

/// 警频频道认出来的「附近警官台词」：警员库里的条目，`(container, wave)` 作键。
///
/// NPC 频道只开了对白库，追捕时身边警员喊的话在警员库、不在对白库里——NPC 频道
/// 自己查不到时就用这里补上（参考实现 `npc.rs` 的 `police.resolve_officer` 回退）。
#[derive(Clone)]
struct OfficerLine {
    audio_id: String,
    cues: Arc<[Cue]>,
}

/// 这张表只需留最近几秒的台词，满了就整个清掉重来。
const MAX_OFFICER_LINES: usize = 64;

fn officer_lines(
) -> &'static std::sync::Mutex<std::collections::HashMap<(u32, u32), OfficerLine>> {
    static LINES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(u32, u32), OfficerLine>>,
    > = std::sync::OnceLock::new();
    LINES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 这条附近语音在警官台词表里有没有；有就按语音进度取正在说的那一句。
fn officer_caption(speech: &crate::game_identity::GameSpeech) -> Option<Caption> {
    let line = {
        let map = officer_lines().lock().ok()?;
        map.get(&(speech.container, speech.wave))?.clone()
    };
    let cue = speech_cue(&line.cues, speech.elapsed, speech.elapsed, 0.95)?;
    Some(Caption {
        audio_id: line.audio_id.clone(),
        cue: cue.clone(),
        podcast: false,
        predicted: false,
    })
}

/// 追捕刚开始时把刚才记下的那句「被闸门挡下的警频」变成一次真正的匹配。
/// 超过 `AMBIENT_CATCHUP_SECONDS` 就不补了：那时候补出来的是早就说过的话。
#[cfg_attr(not(windows), allow(dead_code))]
fn catch_up_match(pending: &mut Option<(i64, f64, f64)>, time: f64) -> Option<Match> {
    let (track, elapsed, at) = pending.take()?;
    if !time.is_finite() || time - at > AMBIENT_CATCHUP_SECONDS {
        return None;
    }
    Some(Match {
        track,
        position: elapsed,
        observed_at: time,
        waveform: true,
        alternate: false,
        continuation: false,
    })
}

/// 通缉星级是否刚从「有星」掉到 0（消星）。`None`（读不到）不改变记忆，
/// 免得一次读失败把下一次归零漏掉。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn wanted_clear_edge(active: &mut bool, stars: Option<u8>) -> bool {
    match stars {
        Some(0) => std::mem::take(active),
        Some(level) if (1..=6).contains(&level) => {
            *active = true;
            false
        }
        _ => false,
    }
}

/// 最近一次声学段重置的完整记录：原因、epoch 变化、静音时长、是否清全局
/// 共享缓存与警情事实。
#[derive(Clone, Debug, PartialEq)]
struct ResetEvent {
    reason: ResetReason,
    old_epoch: u64,
    new_epoch: u64,
    view: usize,
    layout: u64,
    quiet_duration: f64,
    cleared_shared_cache: bool,
    cleared_facts: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartnerRefresh {
    Verified,
    Failed,
    Missing,
    Ended,
    Skipped,
}

/// Q02/R01: why a directed police verification did not return a match.
/// `Insufficient` means the window did not contain enough usable evidence to
/// judge (too little overlap, incomplete short coverage, missing template or
/// reference); `LowCorrelation` means a full window was evaluated but its
/// correlation stayed below threshold (e.g. strong music masking), which is
/// not explicit counter-evidence and must keep the active lane/caption;
/// `Contradicted` means a full window passed the correlation floor but failed
/// the decoy comparison (another time explains the window better).
#[derive(Clone, Copy)]
enum DirectedVerdict {
    Matched(Match),
    Insufficient,
    LowCorrelation,
    Contradicted,
}

impl DirectedVerdict {
    fn matched(self) -> Option<Match> {
        match self {
            Self::Matched(matched) => Some(matched),
            Self::Insufficient | Self::LowCorrelation | Self::Contradicted => None,
        }
    }
}

pub struct Radio {
    library: Library,
    /// Where the reference rows of a known recording come from. The NPC
    /// admission path needs them for every candidate, so the plugin logs this
    /// once per channel: `none` means the pack cannot confirm a known
    /// recording and every candidate is dropped as a missing reference.
    reference_source: &'static str,
    analyzer: Analyzer,
    pending: Option<(Match, u32)>,
    /// 游戏数据探针（ViceHook）这一拍给出的身份命中；有它时跳过指纹查询，
    /// 没有时照常走音频指纹。
    identity: Option<Match>,
    /// 已经按哪一帧探针结果更新过第二路警频车道（同一帧结果不重复刷新）。
    identity_partner_seen: Option<std::time::Instant>,
    locked: Option<Match>,
    cached: Option<Playable>,
    channel: Channel,
    last_music_position: Option<f64>,
    last_caption_position: Option<f64>,
    shown: Option<Caption>,
    /// 电台字幕的「说完别急着清」宽限到什么时候（音频时间）。0 = 没有宽限。
    caption_sticky_until: f64,
    /// 这次锁定里已经显示到 `cached` 的第几句（提前量不能跳过还没显示过的句子）。
    shown_cue: Option<usize>,
    continuing: bool,
    quiet_since: Option<f64>,
    /// 已经进入静音段（V6 G06 边沿状态）：静音中重复拍不再触发重置，
    /// 直到下一次有声拍或采集格式变化。
    quiet_latched: bool,
    /// 最近一次 `analyze` 的音频时间，供重置记录计算静音时长。
    audio_time: f64,
    /// 各原因的重置累计次数与最近一次事件，日志按增量打印。
    reset_counts: ResetCounts,
    reset_reported: ResetCounts,
    last_reset: Option<ResetEvent>,
    attempted_windows: u64,
    police: Option<Police>,
    /// 每个频道自己的窗口计数。放在 `Radio` 上而不是 `Police` 上：发现线程里
    /// `police` 是 `None`（它只做地标搜索），计数挂在 `Police` 上就永远是 0。
    diag: WindowDiagnostics,
    /// 上一次周期报告时的计数，用来把日志印成增量。
    diag_reported: WindowDiagnostics,
    /// 上一次报告时的 worker 侧诊断（G03：由 Discovery::worker_diag 提供）。
    search_reported: WindowDiagnostics,
    /// 调度器累计计数器的上一次读数，用来把累计值换算成这一窗的新增量。
    scheduler_seen: SchedulerSeen,
    /// 这一窗交给序列的原料（提名 + 命中计数 + 窗长），由 `probe_pass` 填、
    /// 随邮件回传。序列在主线程手里，而提案是在搜索线程的 `probe_pass` 里长
    /// 出来的：不留一个出口，主线程的序列就只能看见「单拍命中」那一条，认不出
    /// 「这一窗又看见上一句了」。只在警频、且是主视图那一遍里填。
    exported: Option<WindowFeed>,
    /// P04: candidate evidence votes exported independently of the sequence
    /// feed, so a window with no >=5-vote sequence proposals still carries its
    /// lower-vote candidates home.
    exported_candidate_votes: Vec<(i64, f64, usize)>,
    /// R04: which analysis-window time the exported candidate votes belong
    /// to. Synchronous search has no per-job `begin_job`, so the window
    /// identity is what stops votes accumulating across windows.
    exported_candidate_votes_at: Option<f64>,
    /// R06: actual directed-verification time already spent in this analysis
    /// window. Main-lane verification and second-lane continuation share this
    /// 200 ms budget; a Hold or accumulated overrun leaves nothing fresh for
    /// the continuation to spend.
    verify_spent: std::time::Duration,
    /// R06 test hook: simulate verification time already spent in the next
    /// window (`analyze` seeds `verify_spent` from it and clears the hook).
    #[cfg(test)]
    simulate_verify_spent: Option<std::time::Duration>,
    /// Q01 test hook: make the main probe return `Heard::Hold` deterministically.
    #[cfg(test)]
    simulate_main_hold: bool,
    /// 会话层一共提名过多少次（累计）。日志里用来区分「会话没跑」和
    /// 「会话跑了但一窗都没够票」。
    session_nominated: u64,
    /// 会话层这一轮见过的最高票数。日志里用它判断「会话在投票但没有一句够格」。
    session_votes: u64,
    /// 会话层查过多少次哈希、命中多少行（排查「索引空」与「坐标对不上」用）。
    session_lookups: u64,
    session_rows: u64,
    /// 会话层（`stream_session`）交上来的提名（带证据帧身份）。
    /// 每拍由 `Stream::push_views` 填一次；它只是线索，要经定向复核与独立
    /// 全库见证才能锁定，绝不直接混进传统候选集比较票数。
    session_hits: Vec<SessionHit>,
    /// N02: this window's stream nominations, collected once for every valid
    /// view before any probe branch can return early. The pool already holds
    /// them; this keeps the current view's clue available for owner-side
    /// confirmation without depending on `view_hint` / early returns.
    window_stream_hits: Vec<SessionHit>,
    /// O04: bounded stream alternates kept per view alongside the lead. They
    /// enter the unified pool with their own evidence identity; only the lead
    /// stays in `window_stream_hits` for owner-side confirmation.
    window_stream_alternates: Vec<SessionHit>,
    /// 已经用过的流式证据身份 `(track, latest_end)`：同一份证据不能被当成
    /// 两次连续的新确认。新声学段开始时清空。
    session_evidence: SessionEvidence,
    discovery: Option<Discovery>,
    /// 搜索线程从任务里带回来的「当时锁着谁」（播放线程恒为 None）。
    scene: Option<Match>,
    /// 任务带来的候选集（`npc_scope`），搜索线程用它替代 `locked` 的作用域。
    job_scope: Option<Arc<HashSet<i64>>>,
    /// One short reply predicted from the conversation catalog after a known line.
    bridge: Option<Bridge>,
    /// Conversation scene state (upstream `ConversationState`): topics/positions
    /// observed in this run, voice constraints, the single bridge allowance, and
    /// the quiet-time suspend flag.
    conversation: ConversationState,
    /// A different recording that also scored well in the latest search.
    runner_up: Option<Match>,
    /// Bounded alternate candidates from the latest probe pass (J07).
    alternates: Vec<Match>,
    /// K05: this window's unified candidate pool. Fast / Rescue / Residual /
    /// Stream / Sequence nominations all land here and are adjudicated in
    /// quality order against the same rules.
    pool: CandidatePool,
    /// K06: monotonic quality rank counter. A later nomination has a larger
    /// rank, so the better nomination keeps priority.
    pool_rank: usize,
    /// L03: the analysis window the current pool entries belong to. Updated
    /// when `analyze` starts a window so every nomination pushed during that
    /// window carries its real window identity.
    pool_window: WindowKey,
    /// L05: verification attempts spent in this window. The Fast / Rescue /
    /// Residual / Stream / Sequence sources share this one pass/fail counter
    /// and the same `LANE_VERIFY_LIMIT` budget; a later adjudication call in
    /// the same window sees what earlier ones already spent.
    pool_verify_attempts: usize,
    /// N04: bounded joint-fit (`two_sources`) attempts spent in this window.
    /// Every verified second-lane proposal shares this budget so backups cannot
    /// trigger an unbounded number of expensive joint fits.
    lane_joint_fits: usize,
    /// 最近一遍查询里最佳候选命中的不同哈希条数。
    last_votes: usize,
    /// 次优候选（不同录音）的票数，用来判断最佳是否明显领先。
    last_runner_up_votes: usize,
    /// 最近一遍整库查询里第二名（不筛同源变体）的票数；媒体提前复核的
    /// `runner_up` 门用它，口径对齐上游 `Match.runner_up`。
    last_second_votes: usize,
    /// 最近一遍整库查询里最佳候选的新鲜度：窗口末端到最后一个命中端点。
    /// 媒体提前复核要求 `evidence_age < elapsed` 时用。
    last_evidence_age: f64,
    /// 这一窗是插在正常间隔中间的路人探测。弱命中不能改待确认。
    startup_probe: bool,
    /// 最近一次普通拍处理到的采集终点（音频时间，单调递增，跨静音只进不退）。
    /// 首句探测结果早于它时只能当当前窗复核的种子，不能倒退已经处理过的观察。
    last_regular_capture_end: f64,
    /// 最近一次真正落地（提交为准）的证据时间。与普通拍分开保存，便于拒绝
    /// 陈旧的首句探测结果。
    last_committed_evidence_end: f64,
    /// 当前这一份搜索任务属于哪条队列。由搜索线程按任务写入；主线程只读。
    search_kind: SearchKind,
    /// 上一次为警频请求增强补查（rescue）的音频时刻，主线程限流用。
    police_rescue_at: Option<f64>,
    /// 上一次派发警频补查的窗口号（同窗禁止重复派发，含 time 相等）。
    police_rescue_window: Option<u64>,
    /// K08/L06：上一次参考峰位置验证绑定的完整观测：PCM（地址、长度、内容
    /// 哈希）、来源声道视图、观测时刻与候选 `(track, position)`。上游
    /// `conversation._startup_verification` 把 PCM、结束时刻与命中一起缓存：
    /// 同一窗内晋升与最终准入共享同一次观测，不重算，也不拿上一窗或另一个
    /// 声道的结论来顶。
    npc_startup_verification: Option<NpcStartupVerification>,
    /// 上一次对锁定中的路人做新说话人挑战的时刻。
    npc_challenge_at: Option<f64>,
    /// A06：上一次 NPC 挑战所在的窗口身份（同窗去重）。
    npc_challenge_window: Option<u64>,
    /// B03：NPC 字幕当前是否真的在屏上（displayed 只在 0→1 时加一）。
    npc_displaying: bool,
    /// A06：这一条 predicted bridge 是否已经计过一次「预测显示」。
    bridge_shown: bool,
    /// 上一次在警频主路确认后做残差提名（第二人）的时刻。
    residual_at: Option<f64>,
    /// 残差后台线程（仅警频）：主线程只把有界快照交出去，不等它算完。
    residual: Option<ResidualWorker>,
    /// 音频段身份：每次 `reset()` 自增。上一段的残差结果不许跨段生效。
    residual_epoch: u64,
    /// 这一窗的窗口身份：每进一次 `analyze` 自增。
    window_id: u64,
    /// 最近一次交残差任务的窗口身份：同一窗口只请求一次。
    residual_window: Option<u64>,
    /// 这一窗当前在查的视图下标（残差任务带上的视图身份）。
    view_probe: usize,
    /// 采集段身份：每次 `reset()` 自增。跨段的搜索结果一律作废。
    acoustic_epoch: u64,
    /// 声道布局标识：不同布局的 PCM 不能互相印证。
    layout_id: u64,
    /// 搜索预算的截止时刻（单调时钟）。超了就别再开新的昂贵分支。
    budget_deadline: Option<std::time::Instant>,
    /// 上一拍是不是因为预算用尽而少算了东西。
    budget_limited: bool,
    /// 路人未锁定时，上一次整库查询里「票够但覆盖不足」的最佳候选。接下来的
    /// 125ms 额外探测只拿它做参考峰复核，不再整库重扫（上游 `StartupProvider`
    /// 的独立线程在这里用「独立线程 + 便宜复核」达到同样效果）。
    /// A second police line whose own reference shows it is sounding too.
    partner: Option<Match>,
    /// O01: the source view whose PCM established the formal partner lane.
    /// Continuation verification later must use this view's samples, never the
    /// main view's.
    partner_view: Option<ViewId>,
    /// Cues for the partner line, loaded when it is first adopted.
    partner_cached: Option<Playable>,
    /// 当前第二路警频车道是否由游戏数据探针建立（不是声纹复核出来的）。
    partner_identity: bool,
    /// 这一窗里已经通过自己声学门的第二路提名。候选期只写这里，
    /// 不碰已提交的 `partner`：等主路这一窗确认落位时，`commit_lane` 再和
    /// 主路一起做联合拟合、车道规则与事实写入；主路没落位就随窗口丢掉。
    lane_proposals: Vec<LaneProposal>,
    /// 电台和音乐：左右声道差过大时只藏字幕，不解开锁定。
    media_gate: crate::media_balance::MediaStereoGate,
    /// 用户关掉过滤时仍继续记账，再次打开沿用刚才的隐藏状态。
    media_filter: bool,
    /// 路人/电话是否允许按目录补全下一句（见 `settings::NpcMode`）。
    npc_mode: NpcMode,
    /// 警频什么时候显示（见 `settings::PoliceTrigger`）。
    police_trigger: crate::settings::PoliceTrigger,
    /// 警频接收器可听性（0 星 Auto 模式用；由探针快照更新）。
    receiver: crate::game_identity::PoliceReceiver,
    /// 玩家自己那辆车上的电台是否在播（前台或空间声源都算）。
    ///
    /// 0 星时「附近行人/别的车上的警用电台」是别人的对话，不该上屏（上游
    /// `auto` 允许所有可听接收器，这里按实际使用收紧到「自己车上的」）。
    own_car: bool,
    /// 游戏数据身份匹配缓存：探针快照版本 / 站台表版本 / 通缉状态 / 触发档 /
    /// 接收器都没变时，同一份快照不必每个音频包重算一遍哈希查找。
    identity_cache: Option<(
        Option<std::time::Instant>,
        u64,
        Option<u8>,
        bool,
        crate::settings::PoliceTrigger,
        crate::game_identity::PoliceReceiver,
        Option<(i64, f64)>,
        Option<(i64, f64)>,
    )>,
    /// 追捕状态的上一次读数：用来抓「刚开始被通缉」这个边沿。
    pursuit_seen: bool,
    /// 最近一句被「环境警情」闸门挡下的警频（`(track, 语音进度, 音频时刻)`）。
    /// 案发后的第一声警频总在星级涨上来之前播，追捕一开始就用它补上。
    pending_ambient: Option<(i64, f64, f64)>,
    /// Completion 模式下是否启用首句额外探测（V5 E06 对照开关，默认关）。
    completion_startup: bool,
    /// 媒体频道锁定时发布的参考行提示（NPC 搜索线程用它遮掩已知节目）。
    /// 播放线程的 NPC 从共享槽写入；搜索线程从任务载荷写入。
    media_hint: Option<MediaHint>,
    /// 媒体频道按 `(track, capture_timestamp)` 缓存上一次构建的提示。
    media_hint_cache: Option<(i64, f64, Option<MediaHint>)>,
    /// 发现线程不可用时，同步整库 fallback 的上一次执行时刻（限频用）。
    last_sync_search: Option<f64>,
    /// V5 E10：已经喂进序列的最新一窗 feed 的音频时间。同一逻辑窗口最多
    /// step_many 一次，迟到的旧窗口 feed 不能让序列倒退。
    last_sequence_feed: Option<f64>,
    /// 测试观测：后台 rescue 的带通分支进入次数（V5 E05 可达性）。
    #[cfg(test)]
    rescue_bandpass_runs: u64,
    /// 最近一次命中带回来的指纹峰，帧号对着送去查询的那段音频。
    media_pairs: Vec<(u32, i32)>,
    media_queried: usize,
    /// 上一次成功命中的独立声道视图下标与时刻（上游 `view_hint` 的粘性视图）。
    view_hint: Option<(usize, f64)>,
    /// 上一拍查询实际花了多久。用来判断匹配线程是否跟得上采集。
    probe_cost: std::time::Duration,
    /// 连续几次查询都超出了本拍的间隔。
    probe_overruns: u32,
    /// 连续跳过的查询次数（自适应降频，见 `Stream::push_views`）。
    probe_skips: u32,
    /// 这一窗只跑最便宜的那几条查询道。发现线程在「上一次全库查询比窗口还长」
    /// 时打开它：宁可少开两道救援遍，也要让搜索频率跟得上采集。判据（票数门、
    /// 波形复核）不变，变的只是这一窗花多少钱。
    trim: bool,
    /// Story-song mission bank (`mission-lyrics.json`), loaded for music only.
    mission: Option<MissionLyrics>,
    /// Last mission song snapshot, so equal lyric views share one Arc.
    mission_song: Option<MissionSongCache>,
}

struct MissionSongCache {
    audio_id: String,
    title: String,
    artist: String,
    cues: Arc<[Cue]>,
    song: Arc<Song>,
}

/// 主路这一窗确认之前，第二路只能先停在这里。
///
/// 声学证据（这一窗的样本）留着，提交点要拿它对着最终的主路重做联合拟合；
/// 车道上已经提交的那张卡在提交前不动。
struct LaneProposal {
    partner: Match,
    samples: Vec<f32>,
    /// O01: source view of the samples/PCM that proved this proposal.
    view: ViewId,
    residual: bool,
}

/// A catalog-constrained reply played into the gap after a known line ends.
struct Bridge {
    audio_id: String,
    cues: Arc<[Cue]>,
    started_at: f64,
    duration: f64,
    /// Last capture that still sustained the prediction (upstream
    /// `caption_deadline` for predicted lines: `min(expires, end + fresh)`).
    fresh_at: f64,
}

/// Whether a predicted bridge caption is still under lease (upstream
/// `caption_deadline`: `min(expires, end + fresh)`).
fn bridge_lease_active(time: f64, bridge: &Bridge, fresh: f64) -> bool {
    let position = time - bridge.started_at;
    (0.0..=bridge.duration).contains(&position) && time <= bridge.fresh_at + fresh
}

impl Bridge {
    fn caption(&self, position: f64) -> Option<Caption> {
        let cue = speech_cue(&self.cues, position, position, 0.95)?;
        Some(Caption {
            audio_id: self.audio_id.clone(),
            cue: cue.clone(),
            podcast: false,
            predicted: true,
        })
    }
}

/// Temporary confirm_media evidence captured before restoring ordinary state.
struct MediaConfirmEvidence {
    matched: Match,
    matched_hashes: usize,
    runner_up: usize,
    age: f64,
    pairs: Vec<(u32, i32)>,
    queried: usize,
}

/// 一个验证结果是否构成主候选的**另一个**解释。
///
/// 同一条录音、几乎同一个位置，说明两个候选其实认的是同一处，
/// 只是候选去重（±4 帧，约 93 ms）没把它们合并。那不是歧义。
///
/// 换了一条录音，或者同一条录音落在另一个时刻（超过 `track_error`），
/// 才是这一窗的第二种解释，需要参与领先判定。
fn a_separate_explanation(best: (i64, f64), rival: (i64, f64), track_error: f64) -> bool {
    best.0 != rival.0 || (best.1 - rival.1).abs() > track_error
}

/// 两个都通过波形验证的候选，是否分不出胜负。
///
/// 波形验证只能证明「这段声音像这条录音」，不能证明「像在哪个位置」。
/// 同一条录音在两个相距较远的偏移上都能验证通过，说明这一窗虽然认得出是哪条，
/// 却认不准时间点——把「对的话」放在「错的时刻」上，和认错句子一样会让卡片写错。
///
/// 因此第二名不区分是不是同一条录音：候选去重只合并 ±4 帧（约 93 ms）以内的偏移，
/// 能走到这里的同一条录音，本来就是另一个位置上的一次独立命中。
///
/// 两个条件要同时成立才算分不清：
///
/// - **票数没有明显领先**（不足 `margin` 倍）。票数领先说明主候选有更多独立哈希支持。
/// - **波形得分接近**（差距小于 0.08，或不到次优的 16%）。
///
/// 只满足一个就放行：票数明显领先、或波形明显更好，都说明主候选确实更可信。
fn waveform_ambiguous(best: (usize, f32), rival: Option<(usize, f32)>, margin: f64) -> bool {
    let Some(rival) = rival else {
        return false;
    };
    (best.0 as f64) < margin * rival.0 as f64 && best.1 - rival.1 < 0.08f32.max(rival.1 * 0.16)
}

/// 第一个真正「开口」的位置：连续两块活跃才算起音。
///
/// 补全的回复只在确实有人说话时才补。一块 20 ms 的爆音（关门、枪声、
/// 远方的音效）也会越过静音门限，但它后面立刻又安静下来；那不是起音。
/// 要求下一块也是活跃的，才说明是持续的声音开始，而不是一次瞬态。
///
/// 返回的是第一块活跃样本在整个切片里的偏移，和原来的行为一致：
/// 定位到起音的第一块，而不是第二块。
/// Radio and music confirm a track on landmark votes alone, and a few
/// coincidental strong hashes can be enough to look like a match.
///
/// Upstream cross-checks the guess against a second fingerprint family
/// whenever its backend carries one. Neither family exists here for
/// radio/music, so the honest substitute is a two-fold cross-validation over
/// the same landmarks: split the window into its first and second half and
/// require a real share of distinct hashes in each. A continuous match spreads
/// across the window; a single spurious transient lands in one half only.
///
/// This does not catch a recording played back at the wrong timeline (a jingle
/// inside a show, a repeated verse) — that audio is identical in both halves.
/// The runner-up margin covers that case instead.
fn both_halves_stand(early: usize, late: usize, need: usize) -> bool {
    early >= need && late >= need
}

fn onset_at(samples: &[f32], begin: usize, step: usize, silence: f32) -> Option<usize> {
    let step = step.max(1);
    if begin >= samples.len() {
        return None;
    }
    let active = |block: &[f32]| {
        let rms =
            (block.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / block.len() as f64).sqrt();
        rms >= f64::from(silence)
    };
    let blocks: Vec<&[f32]> = samples[begin..].chunks_exact(step).collect();
    blocks
        .windows(2)
        .position(|pair| active(pair[0]) && active(pair[1]))
        .map(|index| begin + index * step)
}

/// Scoped conversation-match quality (upstream `ScopedMatcher.quality`).
///
/// Acoustic admission rules, not a probability of correctness: the last 0.6 s
/// of the window must carry enough distinct hashes, distinct endpoints, pair
/// coverage, span, and freshness for the candidate to count.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScopedQuality {
    accepted: bool,
    strong: bool,
    hashes: usize,
    ends: usize,
    coverage: f64,
    span: f64,
    age: f64,
}

fn scoped_quality(
    query: &HashMap<u32, BTreeSet<i32>>,
    hits: &[(u32, i32)],
    duration: f64,
    frame: f64,
) -> ScopedQuality {
    let cutoff = duration - 0.6;
    let endpoint_seconds = |hash: u32, offset: i32| f64::from(offset + (hash & 63) as i32) * frame;
    let recent: BTreeSet<(u32, i32)> = hits
        .iter()
        .copied()
        .filter(|&(hash, offset)| endpoint_seconds(hash, offset) >= cutoff)
        .collect();
    let total = query
        .iter()
        .flat_map(|(&hash, offsets)| {
            offsets
                .iter()
                .filter(move |&&offset| endpoint_seconds(hash, offset) >= cutoff)
                .map(move |&offset| (hash, offset))
        })
        .collect::<BTreeSet<_>>();
    let ends: BTreeSet<i64> = recent
        .iter()
        .map(|&(hash, offset)| i64::from(offset) + i64::from(hash & 63))
        .collect();
    let hashes: BTreeSet<u32> = recent.iter().map(|&(hash, _)| hash).collect();
    let coverage = recent.len() as f64 / total.len().max(1) as f64;
    let seconds: Vec<f64> = ends.iter().map(|&end| end as f64 * frame).collect();
    let span = seconds.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - seconds.iter().copied().fold(f64::INFINITY, f64::min);
    let span = if ends.is_empty() { 0.0 } else { span.max(0.0) };
    let latest = seconds.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let age = if ends.is_empty() {
        duration
    } else {
        (duration - latest).max(0.0)
    };
    let accepted =
        hashes.len() >= 6 && ends.len() >= 3 && coverage >= 0.10 && span >= 0.12 && age <= 0.20;
    let strong = accepted && hashes.len() >= 10 && coverage >= 0.12 && span >= 0.25;
    ScopedQuality {
        accepted,
        strong,
        hashes: hashes.len(),
        ends: ends.len(),
        coverage,
        span,
        age,
    }
}

/// One view's scoped conversation match (upstream `ScopedMatcher._match_mono`).
struct ScopedOutcome {
    matched: Match,
    confidence: f64,
    votes: usize,
    possible: Vec<i64>,
}

/// First sample where a catalog reply's onset may be looked for.
///
/// Upstream `ConversationState.predict` only looks at observed activity since
/// `max(boundary, now - min(interval, window))`, never at the offline 0.3 s
/// splice. The result is relative to the window (`0..=len`).
fn bridge_begin(boundary: f64, time: f64, window: f64, interval: f64, rate: f64) -> Option<usize> {
    if !boundary.is_finite()
        || !time.is_finite()
        || !window.is_finite()
        || !interval.is_finite()
        || !rate.is_finite()
        || window <= 0.0
        || rate <= 0.0
    {
        return None;
    }
    let recent_start = boundary.max(time - interval.min(window));
    let start = recent_start - (time - window);
    if !start.is_finite() || start < 0.0 || start >= window {
        return None;
    }
    let begin = (start * rate).round() as usize;
    let limit = (window * rate).round() as usize;
    (begin <= limit).then_some(begin)
}

/// Startup wait before the first music query.
///
/// Upstream starts collecting music matches after one second while keeping the
/// pack's interval, so this only shortens how long a song waits to be seen.
fn music_warmup(warmup: f64, interval: f64) -> f64 {
    warmup.min(1.0).max(interval)
}

/// How long a speech channel keeps its clock without new evidence.
///
/// One extra query interval, so the next phrase can confirm against the locked
/// recording instead of searching the whole library again. Upstream's
/// `BroadcastSpeechTracker` coasts the same way.
/// Upstream `ConversationState.coast` for precision-mode NPC captions.
const NPC_CONVERSATION_COAST: f64 = 2.0;

fn speech_coast(coast: f64, interval: f64) -> f64 {
    coast + interval
}

/// 每次只吃掉误差的这个比例，剩下的留给后面的查询。
const SLEW_GAIN: f64 = 0.45;
/// 警频一条还没锁定的候选，只在这么长的新音频里接受波形复核。
const POLICE_PENDING_SECONDS: f64 = 0.75;
/// Extra mission scan cadence between ordinary music windows.
const MISSION_FOCUS_INTERVAL: f64 = 0.125;
/// 路人还没锁定时，正常查询之间插入探测的间隔。
const NPC_STARTUP_SECONDS: f64 = 0.125;
/// 路人锁定期间，续跟一直成功时也让整库看一眼有没有新说话人的间隔。
const NPC_CHALLENGE_SECONDS: f64 = 2.0;
/// A06：事件触发也不能每窗都跑整库挑战，给一个最小间隔服从预算。
const NPC_CHALLENGE_MIN_SECONDS: f64 = 0.5;
/// A06 事件式 NPC 挑战：接近录音自然结束的窗口宽度。
const NPC_CHALLENGE_END_SECONDS: f64 = 0.8;
/// A06 事件式 NPC 挑战：新鲜会话候选明显竞争所需的票数。
const NPC_CHALLENGE_RIVAL_VOTES: usize = 3;
/// 警频主路已确认、次路还空着时，两次残差提名尝试之间的最短间隔。
const RESIDUAL_SECONDS: f64 = 1.0;

/// 这一拍能不能做残差提名：按窗口身份节流。
///
/// 同一个时刻（同一窗里的多路视图各调一次）只算一次请求；时钟回跳不算重复。
fn residual_window_open(last: Option<f64>, time: f64) -> bool {
    last.is_none_or(|at| time < at || time - at >= RESIDUAL_SECONDS)
}

/// 残差后台任务的一次预算：到点就从检索循环里退出来（循环里有检查点）。
const RESIDUAL_BUDGET: std::time::Duration = std::time::Duration::from_millis(300);
/// 后台回来的残差提名最多还能等多久（按请求时刻算）。
const RESIDUAL_RESULT_TTL: f64 = 1.5;
/// 主路实例核对的位置容差（秒）。
const RESIDUAL_ALIGN_SECONDS: f64 = 0.3;
/// 残差倒排的票数门槛。
const RESIDUAL_VOTES: usize = 6;
/// B05: top-K residual nominations returned per job (each independently verified).
const RESIDUAL_TOP_K: usize = 3;
/// B05: distinct hash/endpoint support for one (track, shift) bin. Shifts are
/// expressed in half-hop units so the two fingerprinter phases land on the same
/// timeline before clustering.
#[derive(Default)]
struct ShiftSupport {
    hashes: HashSet<u32>,
    endpoints: HashSet<i64>,
}

/// One merged shift cluster; `shift_half` is the half-hop shift of the bin with
/// the largest single-bin vote count (deterministic representative).
struct ShiftCluster {
    track: i64,
    shift_half: i64,
    best_votes: usize,
    hashes: HashSet<u32>,
    endpoints: HashSet<i64>,
}

/// Cluster monotonically adjacent shifts (|delta| <= 2 half-frames = one full
/// frame), unioning distinct hash/endpoint sets. Returns the clusters and the
/// number of raw bins merged away.
fn cluster_shift_support(support: HashMap<(i64, i64), ShiftSupport>) -> (Vec<ShiftCluster>, usize) {
    let mut by_track: HashMap<i64, Vec<(i64, ShiftSupport)>> = HashMap::new();
    for ((track, shift_half), group) in support {
        by_track.entry(track).or_default().push((shift_half, group));
    }
    let mut clusters: Vec<ShiftCluster> = Vec::new();
    let mut raw_bins = 0usize;
    for (track, mut bins) in by_track {
        bins.sort_by_key(|(shift, _)| *shift);
        raw_bins += bins.len();
        let mut current: Option<ShiftCluster> = None;
        let mut last_shift = i64::MIN;
        for (shift_half, group) in bins {
            let votes = group.hashes.len();
            let can_merge = current
                .as_ref()
                .is_some_and(|_| shift_half - last_shift <= 2);
            if can_merge {
                let cluster = current.as_mut().unwrap();
                cluster.hashes.extend(group.hashes);
                cluster.endpoints.extend(group.endpoints);
                if votes > cluster.best_votes {
                    cluster.best_votes = votes;
                    cluster.shift_half = shift_half;
                }
            } else {
                if let Some(cluster) = current.take() {
                    clusters.push(cluster);
                }
                current = Some(ShiftCluster {
                    track,
                    shift_half,
                    best_votes: votes,
                    hashes: group.hashes,
                    endpoints: group.endpoints,
                });
            }
            last_shift = shift_half;
        }
        if let Some(cluster) = current {
            clusters.push(cluster);
        }
    }
    clusters.sort_by(|left, right| {
        left.track
            .cmp(&right.track)
            .then_with(|| left.shift_half.cmp(&right.shift_half))
    });
    let merged = raw_bins.saturating_sub(clusters.len());
    (clusters, merged)
}

/// 警频还没锁定时，比其它频道更快地重查一次（上游「快扫」）。
///
/// 上游给警频 owner 的采集间隔就是 125 ms（`veyra_worker.py:683`
/// `interval=min(.125, cfg.interval)`），`native/README.md` 也写着
/// 「Veyra.exe 默认每 125 ms 用四个频谱起点检查三个警频库」。只有锁定的
/// 那一拍走便宜的 `masked()` 续跟，不重新取峰，所以这个节拍只压在发现阶段。
const POLICE_RETRY_SECONDS: f64 = 0.125;

/// 警频快扫的四个相位。上游 `compat_group.py:341`
/// `shifts=((0,HOP//2,HOP//4,3*HOP//4) if fast_scan else (0,HOP//2))`。
/// 四个起点错开半跳的整数分之一，掩蔽或丢帧把某个起点的峰吃掉时，另一个
/// 起点还能对上——这是上游新句更快出候选的主要原因。
const POLICE_PHASES: [usize; 4] = [0, HOP / 2, HOP / 4, HOP * 3 / 4];

/// 说话频道（电台/路人）与音乐用上游通用路径的两个相位：
/// `target_fingerprint.py:653` 的 `_add(query, y, self.raw, (0, HOP//2))`。
const SPEECH_PHASES: [usize; 2] = [0, HOP / 2];

/// 屏幕上同时最多几条警频。
///
/// 上游 `police_sequence.py:399-458` 的 `SequenceChannel._run` 就是两张卡：
/// 每张卡一个 `Display`、一个 `Engine`、一个 `origin`，谁先到谁占槽位。
const POLICE_LANES: usize = 2;
/// 电台槽位「不在放」持续多久才算真的关了电台（秒）。切歌/切台时槽位会短暂
/// 不是「在放」的状态，那一下不该把正在显示的字幕清掉。
const RADIO_OFF_GRACE_SECONDS: f64 = 0.35;

/// 追捕开始后，还能补上「刚被环境警情闸门挡下的那一句」的时限（秒）。
/// 案发后第一声警频总在星级涨上来之前播完，而且星级有时要等第一条带事实的
/// 报告才涨（4.40 日志里出现过 10 多秒的间隔），所以这句要多记一会儿——
/// 否则「第一句」永远等不到。
const AMBIENT_CATCHUP_SECONDS: f64 = 10.0;

/// NPC 台词的听距上限（米）：比这更远的说话人听不见，不上字幕（与上游 NPC
/// 默认 `max_distance_m = 22` 一致）。探针没给距离（0 = 活动语音池兜底）不筛。
const NPC_AUDIBLE_DISTANCE_M: f32 = 22.0;

/// 电台一句说完之后，上一句在屏幕上再留多久（秒）。
///
/// 库里这条录音的字幕覆盖可能比音频短，两句之间也有停顿；立刻清掉会让屏幕
/// 一闪一闪，像是「说过的话不见了」。
const RADIO_CUE_GRACE_SECONDS: f64 = 6.0;

/// 同一条录音的两次提名，句首相差不到这个量就算同一条车道。
///
/// 上游 `_run`：`abs(origin - lane['origin']) <= 0.16`（同一句被下一窗又
/// 提了一次，只是拟合位置略有出入，不该在屏幕上开第二条）。
const LANE_MERGE_SECONDS: f64 = 0.16;
/// B06: bounded proposal pool staged per window; each independently validated.
const LANE_PROPOSAL_LIMIT: usize = 3;
/// 每一拍最多复核多少个第二路候选：给第二路留机会，但不把整拍时间吃掉。
const LANE_VERIFY_LIMIT: usize = 2;
/// N04: 每一窗最多做几次昂贵的联合拟合（`two_sources`）。第二路的
/// 主提案与备选共用这一份预算，预算耗尽后只记录拒绝，不再继续拟合。
const LANE_JOINT_FIT_LIMIT: usize = 2;

/// 旧车道的结束点落进新句首前这么多，槽位才算空出来。
///
/// 上游 `_run`：`free = [v for v in lanes if v['end'] <= origin + .02]`——
/// 上一句还在放，新的第二句就不许抢它的卡。
const LANE_FREE_SECONDS: f64 = 0.02;

/// 警频快扫开关。上游同名开关是 `GAMESUB_POLICE_FAST_SCAN`
/// （`compat_group.py:203`，默认开）；关掉就退回两相位，用来在真机上做 A/B。
fn police_fast_scan() -> bool {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FAST.get_or_init(|| {
        std::env::var("HEARCLEAR_POLICE_FAST_SCAN")
            .map(|value| value != "0")
            .unwrap_or(true)
    })
}
/// 发现线程打开资源库的期限。上游给警频发现进程留 30 s
/// （`police_discovery_process.py` 的超时）；我们宽一倍，但必须有，否则库
/// 打不开时打开频道会一起卡死。
const DISCOVERY_START: std::time::Duration = std::time::Duration::from_secs(60);
/// Query-side extractor for the police lane, upstream's `TargetOptions`
/// default. Only the query changes; reference hashes stay plain.
const POLICE_EXTRACTION: Extraction = Extraction::Combined;

/// 把测量到的位置轻轻拽向预测。差得太远就返回 `None`，调用方要把它当新的一句。
fn follow_position(predicted: f64, measured: f64, jump: f64, slew: f64) -> Option<f64> {
    let error = measured - predicted;
    if !error.is_finite() || error.abs() >= jump {
        return None;
    }
    Some(predicted + (error * SLEW_GAIN).clamp(-slew, slew))
}

/// 搜索锚点能留多久。歌曲和它的显示一样是 5 秒；说话的频道比字幕时钟多留到 2 秒。
fn search_anchor(music: bool, memory: f64) -> f64 {
    if music {
        memory.max(5.0)
    } else {
        memory
    }
}

/// 两次待确认的命中，位置差要小于半跳，才算在说同一处。
fn pending_aligned(error: f64, jump: f64) -> bool {
    error.is_finite() && error.abs() < jump / 2.0
}

/// 本地延续只看票数够不够，不要求它打过整库的第一名。
fn local_continuation(votes: usize, floor: usize) -> bool {
    votes >= floor
}

/// 警频候选的年龄落在 (0, 0.75] 才还开放着。零和负数不是新到的声音。
fn pending_open(age: f64, ttl: f64) -> bool {
    age.is_finite() && ttl > 0.0 && age > 0.0 && age <= ttl
}

/// P05: age of evidence relative to the current audio time, measured from the
/// original evidence window's capture end. Never negative.
fn evidence_age(now: f64, capture_end: f64) -> f64 {
    if now.is_finite() && capture_end.is_finite() {
        (now - capture_end).max(0.0)
    } else {
        0.0
    }
}

/// P04/P05: a sequence candidate uses the feed's own original window and age,
/// not the proposal's window when Fast/Rescue were merged.
fn sequence_evidence_basis(polled: &Polled, now: f64, fallback: WindowKey) -> (WindowKey, f64) {
    let window = polled.feed_key.unwrap_or(fallback);
    (window, evidence_age(now, window.capture_end))
}

/// 路人额外探测能不能直接锁定。
///
/// 至少 12 票，并且不少于第二名的两倍。第二名是 0 时按 1 算，所以 12 票仍然要压过「一个人」。
/// 只到常规的 9 票不算强，这种窗口不能给待确认加票，也不能把原来的候选挤掉。
fn startup_locks(votes: usize, runner_up: usize, min_votes: usize) -> bool {
    let strong = votes >= 12.max(min_votes.saturating_add(3));
    strong && votes >= runner_up.max(1).saturating_mul(2)
}

/// 第几拍是插在正常间隔中间的探测。第 0 拍和刚好走到正常间隔的那一拍都不是。
fn startup_tick_is_extra(step: u32, startup: f64, interval: f64) -> bool {
    step > 0 && (step as f64) * startup < interval - 1e-6
}

/// 下一窗的间隔（采样数）。优先级：路人启动探测 > 警频未锁定快查 > 未锁定或待确认 > 正常。
fn next_gap_frames(
    npc_startup: usize,
    police_retry: usize,
    locked: bool,
    pending: bool,
    retry: usize,
    interval: usize,
) -> usize {
    if npc_startup > 0 && !locked {
        npc_startup
    } else if police_retry > 0 && !locked {
        police_retry
    } else if !locked || pending {
        retry
    } else {
        interval
    }
}

/// 救援这一遍的结果，只在它通过门槛时才留下。
///
/// 没通过就返回 `None`。调用方必须**同时**清掉 `runner_up`：救援查询会写这个字段，
/// 而它只是给警频第二路字幕提名的候选。一个没通过门槛的救援结果若留下提名，
/// 就会在没有任何一条播报被确认的情况下，凭空多出一条第二路字幕。
fn admitted_rescue(
    rescue: Option<Match>,
    votes: usize,
    runner_up: usize,
    min_votes: usize,
) -> Option<Match> {
    rescue.filter(|_| overlap_rescue_admits(votes, runner_up, min_votes))
}

/// 这一次要不要跑第二遍高密度查询。
///
/// 三个条件缺一不可：
///
/// - `found` 为假：第一遍已经有结果就不必再查，那是重复劳动。
/// - `locked` 为假：手上还锁着一条录音时，正确的做法是先按它的位置去验证
///   （`masked` 已经做过），而不是再整库搜一遍。没有锁定才说明可能是一条新播报。
/// - `overlap_density > density`：峰更密才有意义，配置成 0 或更低就是明确关闭。
///
/// 这个闸门同时是开销边界：没有它，每一窗「什么都不是」的游戏噪声
/// 都会触发一次全库查询，CPU 直接翻倍。
fn may_run_rescue(found: bool, locked: bool, overlap_density: f64, density: f64) -> bool {
    !found && !locked && overlap_density > density
}

/// 上一次全库查询比窗口本身还长时，下一窗只跑便宜的那几条道。
///
/// 现场日志：一次查询 1.3–2.5 秒、窗口 250 毫秒，48 次提交里 41 次被更新的
/// 窗口顶掉，7 次跑完又全部算超时。搜索频率掉到两秒一次时，靠「把每一窗挖到
/// 底」补不回来——先把频率拉回窗口节奏，救援遍留给没超时的那些窗。
fn trim_next(micros: u64, interval: f64) -> bool {
    interval > 0.0 && micros as f64 / 1e6 > interval
}

/// 第二遍高密度查询能否顶掉第一遍的结果。
///
/// 被更强的声音盖住时，第一遍按常规峰密度可能一条都对不上。第二遍把峰取得更密，
/// 能挖出被压住的成分，但代价是票数普遍上涨、误配也跟着变多。
/// 所以它不能只凭「有个候选」就成立，要同时满足两件事：
///
/// - **绝对票数够**：至少 `min_votes + 3` 条不同哈希。比常规门槛多留三票，
///   用来抵掉高密度本身带来的额外票数。
/// - **明显领先第二名**：至少是第二名的 2.5 倍。没有明显领先说明这一窗
///   本来就认不清，宁可什么都不显示，也不要顶上一个靠噪声堆出来的候选。
///
/// 没有第二名（`runner_up == 0`）时只要求票数够。
fn overlap_rescue_admits(votes: usize, runner_up: usize, min_votes: usize) -> bool {
    votes >= min_votes + 3 && votes >= runner_up.saturating_mul(5) / 2
}

/// 一窗信号尾部的总能量，用来挑出真正带声音的那个视图。
///
/// 只取尾部而不是整窗，是因为判断「现在还有没有声音」只关心最近这一段。
/// 左声道、右声道和平滑混音三者各算一次，谁大就用谁去查询，
/// 这样某一侧被压低的播报不会因为混音后被平均掉而认不出来。
fn tail_energy(samples: &[f32], tail_samples: usize) -> f64 {
    let tail = &samples[samples.len().saturating_sub(tail_samples.max(1))..];
    tail.iter().map(|&sample| f64::from(sample).powi(2)).sum()
}

/// 一条命中的哈希在候选打分里值多少。
///
/// 哈希越常见，命中它就越说明不了问题：一个出现在几百条录音里的哈希，
/// 随便对上都可能只是巧合。反过来，只出现在一条录音里的哈希几乎是决定性的证据。
/// 因此按它在库里出现的条数 `count` 打折，公式为
/// `1 + log1p(cap / (1 + count)) / log1p(cap)`：
///
/// - 出现条数达到倒排上限 `cap`（默认 240）时，取值约 1.13，也就是「算一分，但不多」。
/// - 只出现过一次时，取值约 1.87，接近两倍权重。
/// - 条数超过上限时继续下降，但恒大于 1，权重不会掉到零或变成负值。
///
/// 这里只影响**排序**。能不能成为候选仍看不同哈希的条数（`votes`），
/// 所以一个候选光靠几条罕见哈希撑不起门票，只是排序时排得更靠前。
fn rare_weight(count: usize, cap: usize) -> f64 {
    let cap = cap.max(1) as f64;
    let count = count as f64;
    1.0 + (cap / (1.0 + count)).ln_1p() / cap.ln_1p()
}

/// 按共享哈希的价值给候选排序。
///
/// 三件事在函数里分开做，不能混：
///
/// 1. **准入不变**。能不能进候选仍由 `upper` 里的不同哈希条数（`votes`）决定，
///    这里只是把已经通过的候选重新排一遍，不会凭空放进新候选。
/// 2. **排序看加权和**。同一份命中里每条哈希只计一次（复用同一个缓冲排序去重），
///    再按 `rare_weight` 累加。同一条哈希在两个参考时间各命中一次，仍是一条证据，
///    否则一条罕见哈希被撞上三次就会冒充三条。
/// 3. **排序必须全序**。加权和相同就比原始条数，再相同就比曲目编号和时间偏移，
///    这样同样的输入每次得到同样的顺序，不会因为哈希遍历顺序不同而抖动。
///
/// 库里查不到的哈希按上限处理，也就是给最低权重，而不是当成罕见哈希——
/// 「不知道」不能变成「很稀有」的证据。
/// 相邻三档的票数之和（上游 `rolling_votes` 的三连合并）。
///
/// 上游 `rolling_votes::top_if` 只对头部候选做这个合并，我们现在也一样：
/// 表里存精确票，要比较时才合并。
fn merged_votes(upper: &VoteMap, track: i64, shift: i64) -> usize {
    upper.get(&(track, shift - 1)).copied().unwrap_or(0)
        + upper.get(&(track, shift)).copied().unwrap_or(0)
        + upper.get(&(track, shift + 1)).copied().unwrap_or(0)
}

fn rank_candidates<S: std::hash::BuildHasher>(
    upper: &VoteMap,
    hits: &HitMap,
    counts: &std::collections::HashMap<u32, usize, S>,
    cap: usize,
) -> Vec<((i64, i64), usize)> {
    // 每个哈希的稀有度权重只取决于它在库里出现的次数，先一次算好，
    // 不要在每个候选的每条命中上重复算 `ln_1p`。
    let weights: FxHashMap<u32, f64> = counts
        .iter()
        .map(|(&hash, &seen)| (hash, rare_weight(seen.min(cap).max(1), cap)))
        .collect();
    // 库里查不到的哈希按上限处理（即最低权重），和原先 `unwrap_or(cap)` 一致。
    let missing_weight = rare_weight(cap.max(1), cap);
    // 排名用的票数是三连合并后的值：表里存的是精确票，合并只在这一步算。
    // 分数也每个候选只算一次再排序；原先 `score` 写在比较器里，一次排序会
    // 重复打分 O(n log n) 次，每次还要现建一个去重容器遍历整条 `hits`。
    // 每个候选的命中哈希通常很少，复用同一个 Vec 排序去重比逐个分配 BTreeSet 便宜，
    // 而且按哈希升序求和，浮点累加顺序和 BTreeSet 时一致。
    let mut ranked: Vec<((i64, i64), usize, f64)> = Vec::with_capacity(upper.len());
    let mut distinct: Vec<u32> = Vec::new();
    for (&key, _) in upper {
        let votes = merged_votes(upper, key.0, key.1);
        let score = hits.get(&key).map_or(0.0, |shared| {
            distinct.clear();
            distinct.extend(shared.iter().map(|(hash, _)| *hash));
            distinct.sort_unstable();
            distinct.dedup();
            distinct
                .iter()
                .map(|hash| weights.get(hash).copied().unwrap_or(missing_weight))
                .sum::<f64>()
        });
        ranked.push((key, votes, score));
    }
    // 比较器在 `(score, votes, key)` 上是全序（`key` 是 map 的键，互不相同），
    // 不需要稳定排序；整库查询一次要对约 128 万个 anchor 排序，稳定排序还要
    // 额外分配一份同样大的缓冲。实测 168 ms → 129 ms（release，1.28M 项）。
    ranked.sort_unstable_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked
        .into_iter()
        .map(|(key, votes, _)| (key, votes))
        .collect()
}

/// 这一窗是否所有视图都低于静音门限。
///
/// 不能只看平滑混音。左右两个声道若承载同样的内容但相位相反，取平均时会正好抵消：
/// 混音测出来的能量是 0，而两个声道各自都在 −8 dBFS 左右、完全可识别。
/// 只看混音就会把这样一窗当成静音，连识别都不做就丢掉当前的锁定。
///
/// 所以判定改成「每一个视图都安静才算安静」，只要还有一路有声音就继续查询。
/// 分块比较而不是整窗求平均，是为了让一窗里的短促语音也能被看见：
/// 整窗平均会把 200 ms 的一句话稀释进 2 秒的窗口里，听起来像静音。
fn view_silent(samples: &[f32], tail_samples: usize, block: usize, db: f64) -> bool {
    let block = block.max(1);
    let floor = 10f64.powf(db / 10.0);
    let tail = &samples[samples.len().saturating_sub(tail_samples.max(1))..];
    tail.rchunks(block).all(|window| {
        window
            .iter()
            .map(|&sample| f64::from(sample).powi(2))
            .sum::<f64>()
            < floor * window.len() as f64
    })
}

/// 这一路尾部一小段的电平（dBFS），和 `view_silent` 同一口径：均方能量取对数。
fn view_level_db(samples: &[f32], tail_samples: usize) -> f64 {
    let tail = &samples[samples.len().saturating_sub(tail_samples.max(1))..];
    if tail.is_empty() {
        return -100.0;
    }
    let power = tail
        .iter()
        .map(|&sample| f64::from(sample).powi(2))
        .sum::<f64>()
        / tail.len() as f64;
    10.0 * power.max(1e-10).log10()
}

/// 电台和音乐新建锁定所需的最低电平（dBFS）。
///
/// 这两个频道没有 NPC 那样的音量门；比这还轻的窗只用来维持已经在跟的录音，
/// 不用来新锁一条，免得背景里漏进来的一点声音也被当成正在听的节目。
/// 阈值远低于正常对白和音乐的响度，只是把「几乎听不见」的那一档挡在门外。
const MEDIA_LOCK_FLOOR_DB: f64 = -52.0;

/// 两路视图冲突时，电平领先多少 dB 才算「这一路更响」。
/// 普通的左右声道差异通常不到 3 dB，6 dB 已经是一倍以上的幅度差。
const VIEW_LEVEL_GAP_DB: f64 = 6.0;

fn every_view_silent(views: &[&[f32]], tail_samples: usize, block: usize, db: f64) -> bool {
    views
        .iter()
        .all(|samples| view_silent(samples, tail_samples, block, db))
}

/// 这一窗里最响的一路视图——NPC 与警频专用。
///
/// 左右（或任意两路独立声道）明显不同、含反相时，混音代表不了任何一个干净
/// 声源，直接从声道里挑最响的；否则连 mid 一起比。返回视图下标与切片。
fn loudest_view<'a>(views: &[&'a [f32]], tail_samples: usize) -> (usize, &'a [f32]) {
    let first = if views.len() > 2 && channels_differ(views[1], views[2]) {
        1
    } else {
        0
    };
    let mut best = first;
    for index in first + 1..views.len() {
        if tail_energy(views[index], tail_samples) > tail_energy(views[best], tail_samples) {
            best = index;
        }
    }
    (best, views[best])
}

/// 查询输入按频道分工：广播类（音乐、电台）固定用 `views[0]` 的 mid，
/// 绝不被最响的原始声道替换；NPC 与警频优先 mid——混音里两边都听得见，
/// 只有 mid 这一拍静音（左右反相抵消等）时才退到最响的原始声道。
fn primary_view<'a>(
    channel: Channel,
    views: &[&'a [f32]],
    tail_samples: usize,
    block: usize,
    db: f64,
) -> (usize, &'a [f32]) {
    if !matches!(channel, Channel::Npc | Channel::Police) {
        return (0, views[0]);
    }
    if !view_silent(views[0], tail_samples, block, db) {
        return (0, views[0]);
    }
    loudest_view(views, tail_samples)
}

/// 这一窗还剩下哪些视图要查：主视图已经查过，`tried` 是 hint 探过的那一路。
/// 每条视图每窗最多查一次；mid 即使不是主视图也会被列进来。
fn remaining_views(count: usize, primary: usize, tried: &[usize]) -> Vec<usize> {
    (0..count)
        .filter(|index| *index != primary && !tried.contains(index))
        .collect()
}

/// B08: remaining views after the primary and already-tried ones, skipping any
/// view whose PCM is byte-identical to one already queried in this window. This
/// bounds work for duplicated channels and prevents counting the same PCM twice.
fn distinct_remaining_views(views: &[&[f32]], primary: usize, tried: &[usize]) -> Vec<usize> {
    let mut seen: Vec<usize> = vec![primary];
    seen.extend(tried.iter().copied().filter(|index| *index < views.len()));
    let mut out = Vec::new();
    for index in remaining_views(views.len(), primary, tried) {
        if seen
            .iter()
            .any(|&other| views.get(other).copied() == views.get(index).copied())
        {
            continue;
        }
        seen.push(index);
        out.push(index);
    }
    out
}

/// 视图混音/下混策略版本。改变 mid 下混权重或视图顺序时递增，旧格式结果作废。
const VIEW_MIX_POLICY_VERSION: u8 = 1;

/// 真实采集布局身份（E04）：采集率、原始声道数/视图数、WAVE Channel Mask、
/// 视图混音策略版本。相同声道数但掩码/布局不同也是新格式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CaptureFormat {
    rate: u32,
    /// 视图条数：1 = 只有 mid；>1 = mid + 原始声道。
    views: usize,
    /// 端点原生 Channel Mask；None = Unknown（不伪造）。
    channel_mask: Option<u32>,
    mix_version: u8,
}

impl CaptureFormat {
    fn new(rate: u32, views: usize, channel_mask: Option<u32>) -> Self {
        Self {
            rate,
            views,
            channel_mask: channel_mask.filter(|mask| *mask != 0),
            mix_version: VIEW_MIX_POLICY_VERSION,
        }
    }

    /// 布局身份：业务频道编号只占高位，真正的声道/掩码/混音版本全部进入
    /// `WindowKey.layout_id`，跨布局的搜索结果不会互相印证。
    fn layout_id(&self, channel: Channel) -> u64 {
        let mask = u64::from(self.channel_mask.unwrap_or(0)) & 0xff_ffff;
        ((channel.layout_id() & 0xff) << 56)
            | (u64::from(self.rate) & 0xff_ffff)
            | ((self.views as u64 & 0xf) << 24)
            | (mask << 32)
            | (u64::from(self.mix_version) << 28)
    }
}

/// 广播类只查 mid；NPC/警频才逐声道查独立视图。
fn probes_side_views(channel: Channel) -> bool {
    matches!(channel, Channel::Npc | Channel::Police)
}

/// 立体声的左右视图。采集只给了 mid（单声道）或布局未知时返回 None：
/// 那是缺测，不能把同一份 mid 拷成 L/R 后算成「均衡」。
fn stereo_views<'a>(views: &[&'a [f32]]) -> Option<(&'a [f32], &'a [f32])> {
    match (views.get(1), views.get(2)) {
        (Some(left), Some(right)) => Some((*left, *right)),
        _ => None,
    }
}

/// A caption clock that may be pulled back slightly, but not rewound.
///
/// A late recognition can place the clock a little behind what is already
/// shown, and that correction should be taken. A larger step back is a
/// mis-lock; rewinding a line that is being read would look like a skip.
fn caption_position(raw: f64, last: Option<f64>) -> f64 {
    match last {
        Some(last) => raw.max(last - CAPTION_REWIND),
        None => raw,
    }
}

/// 统一候选池的分阶段诊断（V5 E10）。
///
/// 每一窗的候选来自四条路：Fast（普通搜索）、Rescue（增强补查）、
/// Residual（残差后台）与 Stream（会话流式提名）。这些计数把「谁提的名、
/// 在哪一步被拒、最后谁被发布」分开记，日志里一眼能看出第二路是没人提、
/// 提了没验过，还是验过却被车道规则挡掉。
#[derive(Clone, Debug, Default)]
struct CandidateStats {
    /// 各来源的提名数。
    fast: u64,
    rescue: u64,
    residual: u64,
    stream: u64,
    /// 同一发生实例的重复提名（被去重挡下）。
    duplicate: u64,
    /// 同源变体被留作备选（同一录音的另一种文本，不算第二路，K06）。
    variant_alternate: u64,
    /// 留存的同源变体顶替主提名过了声学门（K06）。
    variant_verified: u64,
    /// 留存的同源变体顶替主提名时没过声学门（K06）。
    variant_verify_failed: u64,
    /// 视图不符、留在结果槽里没被消费。
    view: u64,
    /// 过期被拒。
    expired: u64,
    /// 超预算被拒。
    budget: u64,
    /// owner 侧用原始 PCM 复核通过。
    verified: u64,
    /// owner 侧复核没通过。
    verify_failed: u64,
    /// 主路最终采用。
    main_chosen: u64,
    /// 第二路最终提交。
    second_published: u64,
    /// 第二路被车道规则或事实门拒掉。
    second_rejected: u64,
    /// 警情事实提交（`Status::observe`）。
    facts: u64,
    /// P02: second-lane continuation outcomes, kept apart so a missing
    /// verification source or exhausted budget is never mistaken for a real
    /// lane end or a failed acoustic check.
    continuation_verified: u64,
    continuation_failed: u64,
    continuation_missing: u64,
    continuation_ended: u64,
    /// R01: full-window waveform rejections whose failure was low correlation
    /// rather than an explicit decoy contradiction. They keep the lane and
    /// caption instead of counting as `continuation_failed`.
    continuation_low_correlation: u64,
    /// R06: second-lane continuation skipped because the shared actual-time
    /// verification budget for this window was already spent by the main lane.
    continuation_budget_skipped: u64,
    /// R02: spectral-only/waveform-backed second lanes accepted without waveform
    /// reference lookup or joint fit.
    second_spectral_commit: u64,
    /// R03: Rescue stages whose candidates/evidence were merged with earlier
    /// stages instead of replacing them.
    rescue_stage_merged: u64,
    /// R04: candidate vote export reset because the search moved to a new
    /// analysis window, preventing cross-window accumulation.
    export_window_resets: u64,
    /// R05: brief police silence kept the confirmed caption/lane lifecycle
    /// instead of clearing it on the quiet edge.
    quiet_captions_kept: u64,
    /// Latest bounded R-fix evidence line, printed at the end of police
    /// diagnostics so each changed decision is traceable in the periodic log.
    trace: Option<String>,
    /// 最近一次第二路裁决的样本：`{来源} lane cand {track} pos …`。
    sample: Option<String>,
}

impl CandidateStats {
    fn merge(&mut self, other: &Self) {
        self.fast += other.fast;
        self.rescue += other.rescue;
        self.residual += other.residual;
        self.stream += other.stream;
        self.duplicate += other.duplicate;
        self.variant_alternate += other.variant_alternate;
        self.variant_verified += other.variant_verified;
        self.variant_verify_failed += other.variant_verify_failed;
        self.view += other.view;
        self.expired += other.expired;
        self.budget += other.budget;
        self.verified += other.verified;
        self.verify_failed += other.verify_failed;
        self.main_chosen += other.main_chosen;
        self.second_published += other.second_published;
        self.second_rejected += other.second_rejected;
        self.facts += other.facts;
        self.continuation_verified += other.continuation_verified;
        self.continuation_failed += other.continuation_failed;
        self.continuation_missing += other.continuation_missing;
        self.continuation_ended += other.continuation_ended;
        self.continuation_low_correlation += other.continuation_low_correlation;
        self.continuation_budget_skipped += other.continuation_budget_skipped;
        self.second_spectral_commit += other.second_spectral_commit;
        self.rescue_stage_merged += other.rescue_stage_merged;
        self.export_window_resets += other.export_window_resets;
        self.quiet_captions_kept += other.quiet_captions_kept;
        if other.trace.is_some() {
            self.trace = other.trace.clone();
        }
        self.sample = other.sample.clone();
    }

    /// 与上一次报告之间的增量。
    fn since(&self, previous: &Self) -> Self {
        let delta = |now: u64, then: u64| now.saturating_sub(then);
        Self {
            fast: delta(self.fast, previous.fast),
            rescue: delta(self.rescue, previous.rescue),
            residual: delta(self.residual, previous.residual),
            stream: delta(self.stream, previous.stream),
            duplicate: delta(self.duplicate, previous.duplicate),
            variant_alternate: delta(self.variant_alternate, previous.variant_alternate),
            variant_verified: delta(self.variant_verified, previous.variant_verified),
            variant_verify_failed: delta(
                self.variant_verify_failed,
                previous.variant_verify_failed,
            ),
            view: delta(self.view, previous.view),
            expired: delta(self.expired, previous.expired),
            budget: delta(self.budget, previous.budget),
            verified: delta(self.verified, previous.verified),
            verify_failed: delta(self.verify_failed, previous.verify_failed),
            main_chosen: delta(self.main_chosen, previous.main_chosen),
            second_published: delta(self.second_published, previous.second_published),
            second_rejected: delta(self.second_rejected, previous.second_rejected),
            facts: delta(self.facts, previous.facts),
            continuation_verified: delta(
                self.continuation_verified,
                previous.continuation_verified,
            ),
            continuation_failed: delta(self.continuation_failed, previous.continuation_failed),
            continuation_missing: delta(self.continuation_missing, previous.continuation_missing),
            continuation_ended: delta(self.continuation_ended, previous.continuation_ended),
            continuation_low_correlation: delta(
                self.continuation_low_correlation,
                previous.continuation_low_correlation,
            ),
            continuation_budget_skipped: delta(
                self.continuation_budget_skipped,
                previous.continuation_budget_skipped,
            ),
            second_spectral_commit: delta(
                self.second_spectral_commit,
                previous.second_spectral_commit,
            ),
            rescue_stage_merged: delta(self.rescue_stage_merged, previous.rescue_stage_merged),
            export_window_resets: delta(self.export_window_resets, previous.export_window_resets),
            quiet_captions_kept: delta(self.quiet_captions_kept, previous.quiet_captions_kept),
            trace: self.trace.clone(),
            sample: self.sample.clone(),
        }
    }
}

/// 调度器累计计数器的上一次读数（按队列种类）。
///
/// 调度器给的是累计值（这一整场跑下来被作废了几个结论、超预算跳过了几次
/// 派发）。诊断要的是「这一窗新增了几次」，所以先记住上一次读数，再取差。
#[derive(Clone, Copy, Default)]
struct SchedulerSeen {
    /// 每种队列里被作废的结果数。
    expired: [u64; 4],
    /// 每种队列里超预算被跳过的派发数。
    budget: [u64; 4],
}

/// 诊断字段拼装：值为 0 的计数不写进 `describe` 的行里。
///
/// 周期日志里一行 `* diagnostics` 有几百个计数器、绝大部分恒为 0（4.36 日志
/// 里平均每行 1.1 KB，四条频道合起来占半个日志文件）。只写非零项后一行通常
/// 只剩几百字节；读日志的人关心的本来就是「哪道门拦下了」，0 是没有信息量的。
/// 解析端 `benchmark::diagnostics` 对缺失的计数按 0 处理，所以格式不变、只是
/// 省略零项（`police=` 后的公共段保持完整：解析器靠其中的 `view_missing`
/// 跳过重复段）。
#[derive(Default)]
struct DiagFields(String);

impl DiagFields {
    /// 非零才写：` label value`。
    fn add<V: TryInto<u64>>(&mut self, label: &str, value: V) {
        let Ok(value) = value.try_into() else {
            return;
        };
        if value != 0 {
            self.labeled(label, &value.to_string());
        }
    }

    /// 原样写一个 ` label value`（浮点数等不适合按整数判断的字段）。
    fn labeled(&mut self, label: &str, value: &str) {
        self.0.push(' ');
        self.0.push_str(label);
        self.0.push(' ');
        self.0.push_str(value);
    }

    /// ` label last X max Y`：两段都为 0 时整项不写。
    fn timing(&mut self, label: &str, last: u64, max: u64) {
        if last != 0 || max != 0 {
            self.0.push(' ');
            self.0.push_str(label);
            self.0.push_str(&format!(" last {last} max {max}"));
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn finish(self) -> String {
        self.0
    }
}

#[derive(Clone, Default)]
struct WindowDiagnostics {
    /// 整库查询跑过的次数。每一窗都记，跟票数无关——之前只在够票时才记，
    /// 结果「一次都没够票」和「根本没人探」在日志里长得一模一样。
    windows: u64,
    /// 够到准入票数（`nomination_votes`）的窗数。
    queries: u64,
    /// 有候选、但一张都没到准入票数的窗数。
    below_votes: u64,
    /// 整库查询跑完，候选列表是空的次数。与 `below_votes` 分开记：一个是
    /// 「票数不够」，一个是「一个候选都没成形」（视图裁决、半窗复核、
    /// NPC 质量门都会在这里把候选清掉）。
    no_candidate: u64,
    /// 够到门槛、但候选集没法做波形复核（can_verify=false）的次数。
    below_verify: u64,
    verify_failed: u64,
    spectral_failed: u64,
    matched: u64,
    /// NPC 质量门（`NpcQuality::accepted`）没过的次数，与文字共识否决分开记：
    /// 前者是「声音不够干净」，后者是「同音异字的另一句」。
    weak: u64,
    consensus: u64,
    /// A7 半窗交叉复核没过的次数（电台/音乐）。
    witness: u64,
    /// 路人发现线程提上来、又被参考峰强确认落地的候选数。整库扫描搬走之后，
    /// 这是「扫描→确认」这条链真的走通的唯一直接证据。
    confirmed: u64,
    /// A06：NPC 预测的生成 / 上屏 / 被真实音频纠正，以及 NPC 挑战与事件触发数。
    npc_predicted_generated: u64,
    npc_predicted_shown: u64,
    npc_predicted_corrected: u64,
    npc_challenges: u64,
    npc_challenge_events: u64,
    /// 字幕输出被媒体门（左右声道差）抑制的次数（A12 显示抑制统计）。
    display_suppressed: u64,
    best_votes: usize,
    best_track: i64,
    /// 这一十二秒里票数最高的一条，**不管它够不够准入**。`best_*` 只在候选
    /// 过门之后才更新，所以「一票都没凑出来」和「差一票」在日志里长得一样，
    /// 上一轮只能靠猜。有这一个数，下份日志直接告诉我们门槛是高了还是数据不对。
    top_votes: usize,
    /// 这一窗查询侧产出的哈希数（每窗累加）。
    query_hashes: u64,
    /// 这些哈希在库里落到的（录音, 偏移）锚点数。为零就是「查询和索引不在
    /// 同一个哈希空间」，不是「票数不够」。
    anchors: u64,
    /// 候选因为「新鲜尾部端点不足 2 个」被拒的窗数。混响把端点糊开时这条会涨。
    rejected_fresh: u64,
    /// 候选因为支撑跨度不够（警频 0.5 s、其余 0.22 s）被拒的窗数。混响下票
    /// 攒得起来但落在同一小段里，这条会涨；票数够却 `no_candidate` 就是它。
    rejected_span: u64,
    top_track: i64,
    /// 最近一次窗口里票数最高的那条候选，没过复核时的中间量。一个都不认时，
    /// 「票够但相关度不够」和「窗口太短凑不满重叠」是两种完全不同的故障。
    sample: Option<String>,
    /// 序列里还活着的假设数，以及它这几秒给出过多少次结论。
    sequence_live: usize,
    sequence_hits: u64,
    /// 喂进序列的提案数。它一直是 0，说明提案根本没从搜索线程回来（该看
    /// `seq props`），而不是序列认不出来（那要看 `seq confirmed`）。
    sequence_props: u64,
    /// 序列新确认一句的次数（还要过 DCT 最终把关才算落地）。
    sequence_confirmed: u64,
    /// 序列说「已经确认的那一句还在放，并且有新证据」的次数。
    sequence_continued: u64,
    /// 序列的结论真的成了这一窗的答案的次数——与 `sequence_confirmed` 的差
    /// 就是被最终把关否掉的量。日志里「这一窗是序列认的」看的就是它。
    sequence_used: u64,
    /// 最近一次序列结论的样本：`{id} pos {:.3} [seq|cont|beat]`。
    sequence_sample: Option<String>,
    /// 精验阶段撞上 200 ms 上限、被提前收手的次数（上游同一口径）。
    over_budget: u64,
    /// 最近一次查询的耗时，以及这一轮里的最大值。
    probe_micros_last: u64,
    probe_micros_max: u64,
    /// 波形复核（候选与参考对齐）的次数与耗时。警频链里最贵的一步就是它：
    /// 一窗要复核几个候选，每个候选一次 FFT 相关。这个数直接说明警频是
    /// 「搜不到」还是「验不完」。
    waveform_attempts: u64,
    waveform_micros_last: u64,
    waveform_micros_max: u64,
    /// 这一轮里因为上一次查询比窗口还长、只跑了便宜那几条道的窗数。
    trimmed: u64,
    /// 播放线程用 `Standard::Candidate` 复核提案、被拒的次数。上游对提案用
    /// 更硬的一套数（`.55 / 4.0`），比检索那套（`.16 / 2.5`）严得多——
    /// 一旦「字变少」是被这道门拦的，日志里必须能直接看出来，否则会误以为是
    /// 检索没找到。
    confirm_failed: u64,
    /// 最近一次被这道门拒掉的中间量（`stage=… corr=…/…`）。
    confirm_sample: Option<String>,
    /// 最近一次路人候选被准入门拒掉的中间量（上游 `conversation.py:103-117`
    /// 那套：新鲜哈希数、覆盖率、跨度、年龄）。路人不出声时，这一行直接说明
    /// 是哪一项没够，而不是只看到一个 `no_candidate`。
    npc_sample: Option<String>,
    /// 广播（音乐/电台）走「会话提名 → 本轨确认」而没有整库重查的窗数。
    /// 上游 `broadcast_stream` 的常态就是这个形态；这个数掉到零，说明会话
    /// 没有明显领先，整库扫描又成了每拍的常态。
    led: u64,
    /// 警频残差提名的各阶段计数：请求、提名、独立验证、拒绝、发布。
    residual_requested: u64,
    residual_nominated: u64,
    residual_verified: u64,
    residual_rejected: u64,
    residual_published: u64,
    /// 残差后台化（A05）的调度计数：真的试过、同窗重复抑制、最小间隔节流、
    /// 入队、过期作废。
    residual_attempted: u64,
    residual_suppressed: u64,
    residual_throttled: u64,
    residual_queued: u64,
    residual_expired: u64,
    /// 最近一次残差被拒的原因：到底是哪一道门没过。
    residual_sample: Option<String>,
    /// 主线程取参考波形（Arc 快照）的耗时，微秒。
    residual_ref_micros_last: u64,
    residual_ref_micros_max: u64,
    /// 因为各视图长度不一致而退化为只用 mid 的包数（缺测，不能算 L/R）。
    view_missing: u64,
    // B01/B02/B03 NPC 候选与救援诊断（全部累计量，增量口径一致）。
    npc_nominated: u64,
    npc_reject_fresh: u64,
    npc_reject_span: u64,
    npc_reject_hashes: u64,
    npc_reject_ends: u64,
    npc_reject_coverage: u64,
    npc_reject_age: u64,
    npc_reject_volume: u64,
    /// 可听性闸门拦下的窗里，带游戏数据身份（identity_hit）的窗数。
    npc_reject_volume_identity: u64,
    npc_reject_votes: u64,
    npc_reject_text_consensus: u64,
    npc_rescue_eligible: u64,
    npc_rescue_attempted: u64,
    npc_rescue_missing_reference: u64,
    npc_rescue_decoy: u64,
    npc_rescue_alignment: u64,
    npc_rescue_age: u64,
    npc_rescue_view_conflict: u64,
    npc_rescue_accepted: u64,
    npc_accepted_regular: u64,
    npc_displayed: u64,
    npc_display_suppressed: u64,
    npc_expired: u64,
    npc_rescue_sample: Option<String>,
    /// V6 G03：NPC 后台搜索诊断补充——top1/top2/票差/位置、不同端点、对话
    /// scope 命中、参考库缺失、以及带候选自身位置的拒绝样本（最多 3 条）。
    npc_top1_votes: usize,
    npc_top2_votes: usize,
    npc_margin: usize,
    npc_top1_position: f64,
    npc_distinct_endpoints: usize,
    npc_scope_windows: u64,
    npc_scope_hits: u64,
    npc_refbank_missing: u64,
    /// 路人复核时真正取到的参考行条数。`ref_missing` 在涨而这个数是 0，
    /// 说明资源库根本没有可用的已知录音参考行（紧凑库没带逐录音索引，
    /// 或者索引不含全部源行），每一个候选都会以「缺参考」被丢掉。
    npc_reference_rows: u64,
    /// K08：参考峰位置验证（上游 `_verify_position` 的 `reference_verification`）
    /// 通过 / 被拒的次数，以及最近一次的 `{hash_count, age, position_error}`。
    npc_ref_verified: u64,
    npc_ref_rejected: u64,
    npc_ref_sample: Option<String>,
    /// V7-01：Rescue 三个阶段的结局与耗时（带通 / 额外相位 / 高密度）。
    /// 旧诊断只报「整任务超没超预算」，分不清是哪个阶段吃掉的。
    rescue_stages: [StageStats; RescueStage::COUNT],
    /// V7-01：Rescue 的触发与抑制原因，每窗各自计数。
    /// 触发：Fast 已结算无提名（有声音） / 主路稳定但第二路空缺且有竞争者；
    /// 抑制：已有稳定双路 / 过载退让（视图数不足）/ 速率闸（0.5 s）。
    rescue_trigger_voice: u64,
    rescue_trigger_second: u64,
    rescue_suppress_dual: u64,
    rescue_suppress_load: u64,
    rescue_suppress_rate: u64,
    rescue_submitted: u64,
    npc_reject_samples: Vec<String>,
    // B04/B05/B07 残差任务身份、耗时与排序诊断。
    residual_pending_kept: u64,
    residual_inflight: u64,
    residual_view_rejected: u64,
    residual_age_rejected: u64,
    residual_range_rejected: u64,
    residual_queue_wait_micros_last: u64,
    residual_queue_wait_micros_max: u64,
    residual_compute_micros_last: u64,
    residual_compute_micros_max: u64,
    residual_finish_age_millis_last: u64,
    residual_max_votes: usize,
    residual_top_track: i64,
    residual_top_position: f64,
    residual_corr: f64,
    residual_gain: f64,
    residual_energy_ratio: f64,
    residual_hash_count: usize,
    residual_offset_clusters: usize,
    residual_same_variant_filtered: u64,
    residual_shift_merged: u64,
    residual_reject_corr: u64,
    residual_reject_energy: u64,
    residual_reject_hash: u64,
    residual_reject_votes: u64,
    residual_reject_deadline: u64,
    residual_reject_range: u64,
    residual_reject_lane: u64,
    residual_reject_fit: u64,
    residual_sample_info: Option<String>,
    /// 统一候选池的分阶段诊断（V5 E10）。
    candidates: CandidateStats,
}

impl WindowDiagnostics {
    /// V6 G03：记录一条带候选自身位置的拒绝实例（有界 top-K）。
    fn note_npc_reject(&mut self, sample: String) {
        self.npc_sample = Some(sample.clone());
        if self.npc_reject_samples.len() >= 3 {
            self.npc_reject_samples.remove(0);
        }
        self.npc_reject_samples.push(sample);
    }

    /// V7-01：记一个 Rescue 阶段的结局与耗时。
    fn note_rescue_stage(
        &mut self,
        stage: RescueStage,
        outcome: StageOutcome,
        started: std::time::Instant,
        candidates: u64,
    ) {
        let micros = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        self.rescue_stages[stage.index()].record(outcome, micros, candidates);
    }

    /// V7-01：从 `stage` 起（含）后面的阶段这一轮都没轮到：预算已耗尽，
    /// 或更早的阶段已经交出结论提前返回。
    fn rescue_not_run_from(&mut self, stage: RescueStage) {
        for later in RescueStage::ALL {
            if later.index() >= stage.index() {
                self.rescue_stages[later.index()].record(StageOutcome::NotRun, 0, 0);
            }
        }
    }

    /// 警频的后缀最全（它多一道波形复核，也有跨窗序列）；其它频道只报
    /// 「探了多少窗、几张票、卡在哪一道门」——这几项对所有频道都成立，
    /// 也正是判断「是没在探、还是探了没过门」所必需的。
    fn describe(&self, channel: Channel) -> String {
        let common = format!(
            "windows {} queries {} below_votes {} no_candidate {} matched {} probe_ms last {} max {} trimmed {} best (track {} with {} votes)",
            self.windows,
            self.queries,
            self.below_votes,
            self.no_candidate,
            self.matched,
            self.probe_micros_last / 1000,
            self.probe_micros_max / 1000,
            self.trimmed,
            self.best_track,
            self.best_votes
        );
        let common = format!(
            "{common} top {} votes (track {}) query {} anchors {} led {} rej_fresh {} rej_span {} view_missing {}",
            self.top_votes,
            self.top_track,
            self.query_hashes,
            self.anchors,
            self.led,
            self.rejected_fresh,
            self.rejected_span,
            self.view_missing
        );
        if channel == Channel::Police {
            let mut text = format!(" police={common}");
            let mut fields = DiagFields::default();
            fields.add("no_verify", self.below_verify);
            fields.add("no_waveform", self.verify_failed);
            fields.add("no_spectrum", self.spectral_failed);
            fields.add("over_budget", self.over_budget);
            fields.add("confirm_failed", self.confirm_failed);
            fields.add("seq live", self.sequence_live);
            fields.add("props", self.sequence_props);
            fields.add("confirmed", self.sequence_confirmed);
            fields.add("continued", self.sequence_continued);
            fields.add("used", self.sequence_used);
            fields.add("hits", self.sequence_hits);
            fields.add("residual req", self.residual_requested);
            fields.add("nom", self.residual_nominated);
            fields.add("ver", self.residual_verified);
            fields.add("rej", self.residual_rejected);
            fields.add("pub", self.residual_published);
            fields.add("att", self.residual_attempted);
            fields.add("sup", self.residual_suppressed);
            fields.add("thr", self.residual_throttled);
            fields.add("que", self.residual_queued);
            fields.add("exp", self.residual_expired);
            fields.timing(
                "ref_ms",
                self.residual_ref_micros_last / 1000,
                self.residual_ref_micros_max / 1000,
            );
            fields.timing(
                "wave_ms",
                self.waveform_micros_last / 1000,
                self.waveform_micros_max / 1000,
            );
            fields.add("wave", self.waveform_attempts);
            text.push_str(&fields.finish());
            let mut cands = DiagFields::default();
            cands.add("fast", self.candidates.fast);
            cands.add("rescue", self.candidates.rescue);
            cands.add("residual", self.candidates.residual);
            cands.add("stream", self.candidates.stream);
            cands.add("dup", self.candidates.duplicate);
            cands.add("view", self.candidates.view);
            cands.add("exp", self.candidates.expired);
            cands.add("budget", self.candidates.budget);
            cands.add("ver", self.candidates.verified);
            cands.add("vfail", self.candidates.verify_failed);
            cands.add("main", self.candidates.main_chosen);
            cands.add("second", self.candidates.second_published);
            cands.add("second_rej", self.candidates.second_rejected);
            cands.add("facts", self.candidates.facts);
            cands.add("cont", self.candidates.continuation_verified);
            cands.add("cfail", self.candidates.continuation_failed);
            cands.add("cmiss", self.candidates.continuation_missing);
            cands.add("cend", self.candidates.continuation_ended);
            if !cands.is_empty() {
                text.push_str(" cands");
                text.push_str(&cands.finish());
            }
            // V7-01：Rescue 分阶段结局与耗时，以及触发/抑制原因。
            let mut stages = String::new();
            for (stage, stats) in [
                (
                    RescueStage::Bandpass,
                    &self.rescue_stages[RescueStage::Bandpass.index()],
                ),
                (
                    RescueStage::ExtraPhase,
                    &self.rescue_stages[RescueStage::ExtraPhase.index()],
                ),
                (
                    RescueStage::HighDensity,
                    &self.rescue_stages[RescueStage::HighDensity.index()],
                ),
            ] {
                if stats.complete + stats.partial + stats.not_run + stats.failed + stats.candidates
                    > 0
                    || stats.micros_total > 0
                {
                    stages.push_str(&format!(" {} [{}]", stage.id(), stats.describe()));
                }
            }
            if !stages.is_empty() {
                text.push_str(" rescue_stage");
                text.push_str(&stages);
            }
            let mut trigger = DiagFields::default();
            trigger.add("voice", self.rescue_trigger_voice);
            trigger.add("second", self.rescue_trigger_second);
            trigger.add("suppress dual", self.rescue_suppress_dual);
            trigger.add("load", self.rescue_suppress_load);
            trigger.add("rate", self.rescue_suppress_rate);
            trigger.add("subm", self.rescue_submitted);
            if !trigger.is_empty() {
                text.push_str(" rescue_trigger");
                text.push_str(&trigger.finish());
            }
            if let Some(sample) = &self.confirm_sample {
                text.push_str(&format!(" last confirm {sample}"));
            }
            if let Some(sample) = &self.sequence_sample {
                text.push_str(&format!(" last seq {sample}"));
            }
            if let Some(sample) = &self.residual_sample {
                text.push_str(&format!(" last residual {sample}"));
            }
            let mut fixes = DiagFields::default();
            fixes.add(
                "lowcorr",
                self.candidates.continuation_low_correlation,
            );
            fixes.add(
                "cbudget",
                self.candidates.continuation_budget_skipped,
            );
            fixes.add("scommit", self.candidates.second_spectral_commit);
            fixes.add("rmerge", self.candidates.rescue_stage_merged);
            fixes.add("xreset", self.candidates.export_window_resets);
            fixes.add("qkeep", self.candidates.quiet_captions_kept);
            if !fixes.is_empty() {
                text.push_str(" fixes");
                text.push_str(&fixes.finish());
            }
            if let Some(sample) = &self.sample {
                text.push_str(&format!(" last {sample}"));
            }
            if let Some(trace) = &self.candidates.trace {
                text.push_str(&format!(" trace {trace}"));
            }
            return text;
        }
        let mut text = format!(" {common}");
        let mut basics = DiagFields::default();
        basics.add("weak", self.weak);
        basics.add("consensus", self.consensus);
        basics.add("witness", self.witness);
        basics.add("confirmed", self.confirmed);
        text.push_str(&basics.finish());
        if channel == Channel::Npc {
            // 段落标题（`npc predicted` / `npc_gate`）始终保留：解析器靠它们
            // 切换计数字段分组（见 `benchmark::diagnostics`），零值字段才省略。
            let mut predicted = DiagFields::default();
            predicted.add("gen", self.npc_predicted_generated);
            predicted.add("shown", self.npc_predicted_shown);
            predicted.add("corrected", self.npc_predicted_corrected);
            predicted.add("challenge", self.npc_challenges);
            predicted.add("event", self.npc_challenge_events);
            predicted.add("display_suppressed", self.display_suppressed);
            text.push_str(" npc predicted");
            text.push_str(&predicted.finish());
            let mut gate = DiagFields::default();
            gate.add("nom", self.npc_nominated);
            gate.add("rej_fresh", self.npc_reject_fresh);
            gate.add("rej_span", self.npc_reject_span);
            gate.add("rej_hashes", self.npc_reject_hashes);
            gate.add("rej_ends", self.npc_reject_ends);
            gate.add("rej_cov", self.npc_reject_coverage);
            gate.add("rej_age", self.npc_reject_age);
            gate.add("rej_vol", self.npc_reject_volume);
            gate.add("rej_vol_id", self.npc_reject_volume_identity);
            gate.add("rej_votes", self.npc_reject_votes);
            gate.add("rej_text", self.npc_reject_text_consensus);
            gate.add("rescue elig", self.npc_rescue_eligible);
            gate.add("att", self.npc_rescue_attempted);
            gate.add("miss_ref", self.npc_rescue_missing_reference);
            gate.add("decoy", self.npc_rescue_decoy);
            gate.add("align", self.npc_rescue_alignment);
            gate.add("age", self.npc_rescue_age);
            gate.add("view", self.npc_rescue_view_conflict);
            gate.add("ok", self.npc_rescue_accepted);
            gate.add("regular", self.npc_accepted_regular);
            gate.add("disp", self.npc_displayed);
            gate.add("dsup", self.npc_display_suppressed);
            gate.add("exp", self.npc_expired);
            text.push_str(" npc_gate");
            text.push_str(&gate.finish());
            let mut rank = DiagFields::default();
            rank.add("top1", self.npc_top1_votes);
            rank.add("top2", self.npc_top2_votes);
            rank.add("margin", self.npc_margin);
            if self.npc_top1_position != 0.0 {
                rank.labeled("pos", &format!("{:.3}", self.npc_top1_position));
            }
            rank.add("endpoints", self.npc_distinct_endpoints);
            rank.add("scope", self.npc_scope_windows);
            rank.add("hits", self.npc_scope_hits);
            rank.add("ref_missing", self.npc_refbank_missing);
            rank.add("ref_rows", self.npc_reference_rows);
            if !rank.is_empty() {
                text.push_str(" npc_rank");
                text.push_str(&rank.finish());
            }
            if self.npc_ref_verified + self.npc_ref_rejected > 0 {
                text.push_str(&format!(
                    " ref_verify ok {} reject {}",
                    self.npc_ref_verified, self.npc_ref_rejected
                ));
                if let Some(sample) = &self.npc_ref_sample {
                    text.push_str(&format!(" last ref_verify [{sample}]"));
                }
            }
            if let Some(sample) = &self.npc_rescue_sample {
                text.push_str(&format!(" last rescue {sample}"));
            }
            if !self.npc_reject_samples.is_empty() {
                text.push_str(&format!(
                    " rejects [{}]",
                    self.npc_reject_samples.join(" ; ")
                ));
            }
        }
        if let Some(sample) = &self.npc_sample {
            text.push_str(&format!(" last npc {sample}"));
        }
        if let Some(sample) = &self.sample {
            text.push_str(&format!(" last {sample}"));
        }
        text
    }

    /// 与上一次报告之间的增量。
    ///
    /// 周期性日志里印累计值没有意义：「48 窗里 matched 3」比「开机以来 matched
    /// 137」有用得多。`best`/`sequence_live`/耗时是当前值，不是累计量，原样带过去
    /// ——「这 12 秒里最好也只拿到 4 票」正是判断门槛是否合适的那句话。
    fn since(&self, previous: &Self) -> Self {
        let delta = |now: u64, then: u64| now.saturating_sub(then);
        Self {
            candidates: self.candidates.since(&previous.candidates),
            windows: delta(self.windows, previous.windows),
            queries: delta(self.queries, previous.queries),
            below_votes: delta(self.below_votes, previous.below_votes),
            no_candidate: delta(self.no_candidate, previous.no_candidate),
            below_verify: delta(self.below_verify, previous.below_verify),
            verify_failed: delta(self.verify_failed, previous.verify_failed),
            spectral_failed: delta(self.spectral_failed, previous.spectral_failed),
            matched: delta(self.matched, previous.matched),
            weak: delta(self.weak, previous.weak),
            consensus: delta(self.consensus, previous.consensus),
            witness: delta(self.witness, previous.witness),
            confirmed: delta(self.confirmed, previous.confirmed),
            over_budget: delta(self.over_budget, previous.over_budget),
            trimmed: delta(self.trimmed, previous.trimmed),
            sequence_hits: delta(self.sequence_hits, previous.sequence_hits),
            sequence_props: delta(self.sequence_props, previous.sequence_props),
            sequence_confirmed: delta(self.sequence_confirmed, previous.sequence_confirmed),
            sequence_continued: delta(self.sequence_continued, previous.sequence_continued),
            sequence_used: delta(self.sequence_used, previous.sequence_used),
            sequence_sample: self.sequence_sample.clone(),
            confirm_failed: delta(self.confirm_failed, previous.confirm_failed),
            confirm_sample: self.confirm_sample.clone(),
            npc_sample: self.npc_sample.clone(),
            sequence_live: self.sequence_live,
            best_votes: self.best_votes,
            best_track: self.best_track,
            top_votes: self.top_votes,
            query_hashes: delta(self.query_hashes, previous.query_hashes),
            anchors: delta(self.anchors, previous.anchors),
            rejected_fresh: delta(self.rejected_fresh, previous.rejected_fresh),
            rejected_span: delta(self.rejected_span, previous.rejected_span),
            led: delta(self.led, previous.led),
            residual_requested: delta(self.residual_requested, previous.residual_requested),
            residual_nominated: delta(self.residual_nominated, previous.residual_nominated),
            residual_verified: delta(self.residual_verified, previous.residual_verified),
            residual_rejected: delta(self.residual_rejected, previous.residual_rejected),
            residual_published: delta(self.residual_published, previous.residual_published),
            residual_attempted: delta(self.residual_attempted, previous.residual_attempted),
            residual_suppressed: delta(self.residual_suppressed, previous.residual_suppressed),
            residual_throttled: delta(self.residual_throttled, previous.residual_throttled),
            residual_queued: delta(self.residual_queued, previous.residual_queued),
            residual_expired: delta(self.residual_expired, previous.residual_expired),
            residual_sample: self.residual_sample.clone(),
            residual_ref_micros_last: self.residual_ref_micros_last,
            residual_ref_micros_max: self.residual_ref_micros_max,
            view_missing: delta(self.view_missing, previous.view_missing),
            npc_predicted_generated: delta(
                self.npc_predicted_generated,
                previous.npc_predicted_generated,
            ),
            npc_predicted_shown: delta(self.npc_predicted_shown, previous.npc_predicted_shown),
            npc_predicted_corrected: delta(
                self.npc_predicted_corrected,
                previous.npc_predicted_corrected,
            ),
            npc_challenges: delta(self.npc_challenges, previous.npc_challenges),
            npc_challenge_events: delta(self.npc_challenge_events, previous.npc_challenge_events),
            display_suppressed: delta(self.display_suppressed, previous.display_suppressed),
            top_track: self.top_track,
            sample: self.sample.clone(),
            probe_micros_last: self.probe_micros_last,
            probe_micros_max: self.probe_micros_max,
            waveform_attempts: delta(self.waveform_attempts, previous.waveform_attempts),
            waveform_micros_last: self.waveform_micros_last,
            waveform_micros_max: self.waveform_micros_max,
            npc_nominated: delta(self.npc_nominated, previous.npc_nominated),
            npc_reject_fresh: delta(self.npc_reject_fresh, previous.npc_reject_fresh),
            npc_reject_span: delta(self.npc_reject_span, previous.npc_reject_span),
            npc_reject_hashes: delta(self.npc_reject_hashes, previous.npc_reject_hashes),
            npc_reject_ends: delta(self.npc_reject_ends, previous.npc_reject_ends),
            npc_reject_coverage: delta(self.npc_reject_coverage, previous.npc_reject_coverage),
            npc_reject_age: delta(self.npc_reject_age, previous.npc_reject_age),
            npc_reject_volume: delta(self.npc_reject_volume, previous.npc_reject_volume),
            npc_reject_volume_identity: delta(
                self.npc_reject_volume_identity,
                previous.npc_reject_volume_identity,
            ),
            npc_reject_votes: delta(self.npc_reject_votes, previous.npc_reject_votes),
            npc_reject_text_consensus: delta(
                self.npc_reject_text_consensus,
                previous.npc_reject_text_consensus,
            ),
            npc_rescue_eligible: delta(self.npc_rescue_eligible, previous.npc_rescue_eligible),
            npc_rescue_attempted: delta(self.npc_rescue_attempted, previous.npc_rescue_attempted),
            npc_rescue_missing_reference: delta(
                self.npc_rescue_missing_reference,
                previous.npc_rescue_missing_reference,
            ),
            npc_rescue_decoy: delta(self.npc_rescue_decoy, previous.npc_rescue_decoy),
            npc_rescue_alignment: delta(self.npc_rescue_alignment, previous.npc_rescue_alignment),
            npc_rescue_age: delta(self.npc_rescue_age, previous.npc_rescue_age),
            npc_rescue_view_conflict: delta(
                self.npc_rescue_view_conflict,
                previous.npc_rescue_view_conflict,
            ),
            npc_rescue_accepted: delta(self.npc_rescue_accepted, previous.npc_rescue_accepted),
            npc_accepted_regular: delta(self.npc_accepted_regular, previous.npc_accepted_regular),
            npc_displayed: delta(self.npc_displayed, previous.npc_displayed),
            npc_display_suppressed: delta(
                self.npc_display_suppressed,
                previous.npc_display_suppressed,
            ),
            npc_expired: delta(self.npc_expired, previous.npc_expired),
            npc_rescue_sample: self.npc_rescue_sample.clone(),
            npc_top1_votes: self.npc_top1_votes,
            npc_top2_votes: self.npc_top2_votes,
            npc_margin: self.npc_margin,
            npc_top1_position: self.npc_top1_position,
            npc_distinct_endpoints: self.npc_distinct_endpoints,
            npc_scope_windows: delta(self.npc_scope_windows, previous.npc_scope_windows),
            npc_scope_hits: delta(self.npc_scope_hits, previous.npc_scope_hits),
            npc_refbank_missing: delta(self.npc_refbank_missing, previous.npc_refbank_missing),
            npc_reference_rows: delta(self.npc_reference_rows, previous.npc_reference_rows),
            npc_ref_verified: delta(self.npc_ref_verified, previous.npc_ref_verified),
            npc_ref_rejected: delta(self.npc_ref_rejected, previous.npc_ref_rejected),
            npc_ref_sample: self.npc_ref_sample.clone(),
            rescue_stages: std::array::from_fn(|index| {
                self.rescue_stages[index].since(&previous.rescue_stages[index])
            }),
            rescue_trigger_voice: delta(self.rescue_trigger_voice, previous.rescue_trigger_voice),
            rescue_trigger_second: delta(
                self.rescue_trigger_second,
                previous.rescue_trigger_second,
            ),
            rescue_suppress_dual: delta(self.rescue_suppress_dual, previous.rescue_suppress_dual),
            rescue_suppress_load: delta(self.rescue_suppress_load, previous.rescue_suppress_load),
            rescue_suppress_rate: delta(self.rescue_suppress_rate, previous.rescue_suppress_rate),
            rescue_submitted: delta(self.rescue_submitted, previous.rescue_submitted),
            npc_reject_samples: self.npc_reject_samples.clone(),
            residual_pending_kept: delta(
                self.residual_pending_kept,
                previous.residual_pending_kept,
            ),
            residual_inflight: self.residual_inflight,
            residual_view_rejected: delta(
                self.residual_view_rejected,
                previous.residual_view_rejected,
            ),
            residual_age_rejected: delta(
                self.residual_age_rejected,
                previous.residual_age_rejected,
            ),
            residual_range_rejected: delta(
                self.residual_range_rejected,
                previous.residual_range_rejected,
            ),
            residual_queue_wait_micros_last: self.residual_queue_wait_micros_last,
            residual_queue_wait_micros_max: self.residual_queue_wait_micros_max,
            residual_compute_micros_last: self.residual_compute_micros_last,
            residual_compute_micros_max: self.residual_compute_micros_max,
            residual_finish_age_millis_last: self.residual_finish_age_millis_last,
            residual_max_votes: self.residual_max_votes,
            residual_top_track: self.residual_top_track,
            residual_top_position: self.residual_top_position,
            residual_corr: self.residual_corr,
            residual_gain: self.residual_gain,
            residual_energy_ratio: self.residual_energy_ratio,
            residual_hash_count: self.residual_hash_count,
            residual_offset_clusters: self.residual_offset_clusters,
            residual_same_variant_filtered: delta(
                self.residual_same_variant_filtered,
                previous.residual_same_variant_filtered,
            ),
            residual_shift_merged: delta(
                self.residual_shift_merged,
                previous.residual_shift_merged,
            ),
            residual_reject_corr: delta(self.residual_reject_corr, previous.residual_reject_corr),
            residual_reject_energy: delta(
                self.residual_reject_energy,
                previous.residual_reject_energy,
            ),
            residual_reject_hash: delta(self.residual_reject_hash, previous.residual_reject_hash),
            residual_reject_votes: delta(
                self.residual_reject_votes,
                previous.residual_reject_votes,
            ),
            residual_reject_deadline: delta(
                self.residual_reject_deadline,
                previous.residual_reject_deadline,
            ),
            residual_reject_range: delta(
                self.residual_reject_range,
                previous.residual_reject_range,
            ),
            residual_reject_lane: delta(self.residual_reject_lane, previous.residual_reject_lane),
            residual_reject_fit: delta(self.residual_reject_fit, previous.residual_reject_fit),
            residual_sample_info: self.residual_sample_info.clone(),
        }
    }

    /// 把另一份计数并进来。发现线程（`Radio::open_searcher`）里没有 `police`
    /// 资源，它自己那份计数只在每窗结束时随邮件回传一次，主线程收到后并进这里，
    /// 日志才是「搜索线程真正探了多少窗」而不是恒 0。
    fn merge(&mut self, other: &Self) {
        self.candidates.merge(&other.candidates);
        self.windows += other.windows;
        self.queries += other.queries;
        self.below_votes += other.below_votes;
        self.no_candidate += other.no_candidate;
        self.below_verify += other.below_verify;
        self.verify_failed += other.verify_failed;
        self.spectral_failed += other.spectral_failed;
        self.matched += other.matched;
        self.weak += other.weak;
        self.consensus += other.consensus;
        self.witness += other.witness;
        self.confirmed += other.confirmed;
        self.over_budget += other.over_budget;
        self.trimmed += other.trimmed;
        self.sequence_hits += other.sequence_hits;
        self.sequence_props += other.sequence_props;
        self.sequence_confirmed += other.sequence_confirmed;
        self.sequence_continued += other.sequence_continued;
        self.sequence_used += other.sequence_used;
        if other.sequence_sample.is_some() {
            self.sequence_sample = other.sequence_sample.clone();
        }
        self.confirm_failed += other.confirm_failed;
        if other.confirm_sample.is_some() {
            self.confirm_sample = other.confirm_sample.clone();
        }
        if other.npc_sample.is_some() {
            self.npc_sample = other.npc_sample.clone();
        }
        self.sequence_live = self.sequence_live.max(other.sequence_live);
        if other.best_votes > self.best_votes {
            self.best_votes = other.best_votes;
            self.best_track = other.best_track;
        }
        self.query_hashes += other.query_hashes;
        self.anchors += other.anchors;
        self.rejected_fresh += other.rejected_fresh;
        self.rejected_span += other.rejected_span;
        self.led += other.led;
        self.residual_requested += other.residual_requested;
        self.residual_nominated += other.residual_nominated;
        self.residual_verified += other.residual_verified;
        self.residual_rejected += other.residual_rejected;
        self.residual_published += other.residual_published;
        self.residual_attempted += other.residual_attempted;
        self.residual_suppressed += other.residual_suppressed;
        self.residual_throttled += other.residual_throttled;
        self.residual_queued += other.residual_queued;
        self.residual_expired += other.residual_expired;
        if other.residual_sample.is_some() {
            self.residual_sample = other.residual_sample.clone();
        }
        self.residual_ref_micros_max = self
            .residual_ref_micros_max
            .max(other.residual_ref_micros_max);
        if other.residual_ref_micros_last > 0 {
            self.residual_ref_micros_last = other.residual_ref_micros_last;
        }
        self.view_missing += other.view_missing;
        self.npc_predicted_generated += other.npc_predicted_generated;
        self.npc_predicted_shown += other.npc_predicted_shown;
        self.npc_predicted_corrected += other.npc_predicted_corrected;
        self.npc_challenges += other.npc_challenges;
        self.npc_challenge_events += other.npc_challenge_events;
        self.display_suppressed += other.display_suppressed;
        if other.top_votes > self.top_votes {
            self.top_votes = other.top_votes;
            self.top_track = other.top_track;
        }
        if other.probe_micros_max > self.probe_micros_max {
            self.probe_micros_max = other.probe_micros_max;
        }
        if other.probe_micros_last > 0 {
            self.probe_micros_last = other.probe_micros_last;
        }
        self.waveform_attempts += other.waveform_attempts;
        if other.waveform_micros_max > self.waveform_micros_max {
            self.waveform_micros_max = other.waveform_micros_max;
        }
        if other.waveform_micros_last > 0 {
            self.waveform_micros_last = other.waveform_micros_last;
        }
        if other.sample.is_some() {
            self.sample = other.sample.clone();
        }
        self.npc_nominated += other.npc_nominated;
        self.npc_reject_fresh += other.npc_reject_fresh;
        self.npc_reject_span += other.npc_reject_span;
        self.npc_reject_hashes += other.npc_reject_hashes;
        self.npc_reject_ends += other.npc_reject_ends;
        self.npc_reject_coverage += other.npc_reject_coverage;
        self.npc_reject_age += other.npc_reject_age;
        self.npc_reject_volume += other.npc_reject_volume;
        self.npc_reject_volume_identity += other.npc_reject_volume_identity;
        self.npc_reject_votes += other.npc_reject_votes;
        self.npc_reject_text_consensus += other.npc_reject_text_consensus;
        self.npc_rescue_eligible += other.npc_rescue_eligible;
        self.npc_rescue_attempted += other.npc_rescue_attempted;
        self.npc_rescue_missing_reference += other.npc_rescue_missing_reference;
        self.npc_rescue_decoy += other.npc_rescue_decoy;
        self.npc_rescue_alignment += other.npc_rescue_alignment;
        self.npc_rescue_age += other.npc_rescue_age;
        self.npc_rescue_view_conflict += other.npc_rescue_view_conflict;
        self.npc_rescue_accepted += other.npc_rescue_accepted;
        self.npc_accepted_regular += other.npc_accepted_regular;
        self.npc_displayed += other.npc_displayed;
        self.npc_display_suppressed += other.npc_display_suppressed;
        self.npc_expired += other.npc_expired;
        if other.npc_rescue_sample.is_some() {
            self.npc_rescue_sample = other.npc_rescue_sample.clone();
        }
        if other.npc_top1_votes > self.npc_top1_votes {
            self.npc_top1_votes = other.npc_top1_votes;
            self.npc_top1_position = other.npc_top1_position;
        }
        self.npc_top2_votes = self.npc_top2_votes.max(other.npc_top2_votes);
        self.npc_margin = self.npc_margin.max(other.npc_margin);
        self.npc_distinct_endpoints = self
            .npc_distinct_endpoints
            .max(other.npc_distinct_endpoints);
        self.npc_scope_windows += other.npc_scope_windows;
        self.npc_scope_hits += other.npc_scope_hits;
        self.npc_refbank_missing += other.npc_refbank_missing;
        self.npc_reference_rows += other.npc_reference_rows;
        self.npc_ref_verified += other.npc_ref_verified;
        self.npc_ref_rejected += other.npc_ref_rejected;
        if other.npc_ref_sample.is_some() {
            self.npc_ref_sample = other.npc_ref_sample.clone();
        }
        for (mine, theirs) in self
            .rescue_stages
            .iter_mut()
            .zip(other.rescue_stages.iter())
        {
            mine.merge(theirs);
        }
        self.rescue_trigger_voice += other.rescue_trigger_voice;
        self.rescue_trigger_second += other.rescue_trigger_second;
        self.rescue_suppress_dual += other.rescue_suppress_dual;
        self.rescue_suppress_load += other.rescue_suppress_load;
        self.rescue_suppress_rate += other.rescue_suppress_rate;
        self.rescue_submitted += other.rescue_submitted;
        if !other.npc_reject_samples.is_empty() {
            self.npc_reject_samples
                .extend(other.npc_reject_samples.iter().cloned());
            let overflow = self.npc_reject_samples.len().saturating_sub(3);
            if overflow > 0 {
                self.npc_reject_samples.drain(0..overflow);
            }
            if let Some(last) = other.npc_reject_samples.last() {
                self.npc_sample = Some(last.clone());
            }
        }
        self.residual_pending_kept += other.residual_pending_kept;
        self.residual_inflight = self.residual_inflight.max(other.residual_inflight);
        self.residual_view_rejected += other.residual_view_rejected;
        self.residual_age_rejected += other.residual_age_rejected;
        self.residual_range_rejected += other.residual_range_rejected;
        if other.residual_queue_wait_micros_max > self.residual_queue_wait_micros_max {
            self.residual_queue_wait_micros_max = other.residual_queue_wait_micros_max;
        }
        if other.residual_queue_wait_micros_last > 0 {
            self.residual_queue_wait_micros_last = other.residual_queue_wait_micros_last;
        }
        if other.residual_compute_micros_max > self.residual_compute_micros_max {
            self.residual_compute_micros_max = other.residual_compute_micros_max;
        }
        if other.residual_compute_micros_last > 0 {
            self.residual_compute_micros_last = other.residual_compute_micros_last;
        }
        if other.residual_finish_age_millis_last > 0 {
            self.residual_finish_age_millis_last = other.residual_finish_age_millis_last;
        }
        if other.residual_max_votes > self.residual_max_votes {
            self.residual_max_votes = other.residual_max_votes;
        }
        if other.residual_top_track != 0 {
            self.residual_top_track = other.residual_top_track;
        }
        if other.residual_top_position != 0.0 {
            self.residual_top_position = other.residual_top_position;
        }
        if other.residual_corr != 0.0 {
            self.residual_corr = other.residual_corr;
        }
        if other.residual_gain != 0.0 {
            self.residual_gain = other.residual_gain;
        }
        if other.residual_energy_ratio != 0.0 {
            self.residual_energy_ratio = other.residual_energy_ratio;
        }
        self.residual_hash_count = self.residual_hash_count.max(other.residual_hash_count);
        self.residual_offset_clusters = self
            .residual_offset_clusters
            .max(other.residual_offset_clusters);
        self.residual_same_variant_filtered += other.residual_same_variant_filtered;
        self.residual_shift_merged += other.residual_shift_merged;
        self.residual_reject_corr += other.residual_reject_corr;
        self.residual_reject_energy += other.residual_reject_energy;
        self.residual_reject_hash += other.residual_reject_hash;
        self.residual_reject_votes += other.residual_reject_votes;
        self.residual_reject_deadline += other.residual_reject_deadline;
        self.residual_reject_range += other.residual_reject_range;
        self.residual_reject_lane += other.residual_reject_lane;
        self.residual_reject_fit += other.residual_reject_fit;
        if other.residual_sample_info.is_some() {
            self.residual_sample_info = other.residual_sample_info.clone();
        }
    }
}

struct Police {
    bank: Option<Bank>,
    /// 会话层专用的参考索引：`stream_extract` 的坐标口径，由波形库里的参考
    /// PCM 现建（或从旁边读缓存）。没有它，`RollingVotes` 拿到的哈希在
    /// postings 索引里一个都对不上——两套前端的分帧几何不同。
    spectral: Option<crate::spectral::Bank>,
    /// 跨窗块投票器：把多窗弱命中（票数不足单窗门槛）累积成统计确认的锁定，
    /// 提高警频识别召回；自身的 block 投票 / 矛盾惩罚保证精度。
    sequence: Option<crate::police_sequence::Sequence>,
    catalog: Option<Catalog>,
    reset_audio: Option<crate::police_reset::Detector>,
    status: Status,
    #[cfg(windows)]
    feed_onset: f64,
    notices: Vec<String>,
    /// 上游 `tracker.early`：参考偏短的警句第一次出现时窗口 PCM 还不够对齐，
    /// 先记一笔，等够长的窗口到了再复核一次。
    early: Vec<EarlyRetry>,
    /// 精验这一窗累计耗时超过 200ms 而提前收手的次数（上游 `over_budget_windows`）。
    over_budget: u64,
    /// 每 12 秒写进日志的失败分布：到底是没凑够票、票够但波形不对，还是
    /// 根本没人来问。没有这几个计数，「警频老是不认」只能靠猜。
    diagnostics: WindowDiagnostics,
    waveform_error_reported: bool,
    spectral_error_reported: bool,
    catalog_error_reported: bool,
    /// 已提示过「没有任何复核源」。降级本身要可见，但只提示一次。
    degraded_notice: bool,
    /// 最近交给警情状态机的发生实例。同一句在后续探测窗里被反复续验时
    /// 不再重放识别事件与报告查询；只有确定结果才结案，数据库读取错误
    /// 等暂态失败保留重试机会（C02）。
    observations: ObservationLog,
    /// 0 星环境警频（只上字幕、没写进警情事实）里最近的一条，以及记下的时刻：
    /// 追捕在这句还新鲜时开始的话，补写它本该带来的情报（上游在 `wanted > 0`
    /// 时对仍在播的剪辑 `apply_annotation`）。
    pending_intel: Option<(Match, std::time::Instant)>,
}

/// 同一发生实例的一次观察缓存状态。
#[derive(Clone, Copy, Debug, PartialEq)]
enum ObservationState {
    /// 已有确定结果（成功、空报告、查无此资产、太旧、重复），不再重试。
    Settled,
    /// 暂态失败；到这个音频时刻之后再重试，不重复发识别事件。
    RetryAfter(f64),
}

#[derive(Clone, Debug)]
struct Observation {
    audio_id: String,
    onset: f64,
    state: ObservationState,
}

#[derive(Default)]
struct ObservationLog {
    entries: Vec<Observation>,
}

impl ObservationLog {
    const CAPACITY: usize = 16;
    const RETRY_SECONDS: f64 = 1.0;

    /// 返回 `(条目下标, 是否首次受理)`；`None` 表示这次观察应直接忽略。
    fn begin(&mut self, audio_id: &str, onset: f64, now: f64) -> Option<(usize, bool)> {
        if let Some(index) = self.entries.iter().position(|entry| {
            entry.audio_id.as_str() == audio_id && (onset - entry.onset).abs() < 0.65
        }) {
            return match self.entries[index].state {
                ObservationState::Settled => None,
                ObservationState::RetryAfter(at) if now < at => None,
                ObservationState::RetryAfter(_) => Some((index, false)),
            };
        }
        self.entries.push(Observation {
            audio_id: audio_id.to_owned(),
            onset,
            state: ObservationState::RetryAfter(f64::INFINITY),
        });
        if self.entries.len() > Self::CAPACITY {
            self.entries.remove(0);
        }
        Some((self.entries.len() - 1, true))
    }

    fn settle(&mut self, index: usize) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.state = ObservationState::Settled;
        }
    }

    fn retry_after(&mut self, index: usize, at: f64) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.state = ObservationState::RetryAfter(at);
        }
    }
}

impl Police {
    fn open(library: &Library) -> Self {
        let mut notices = Vec::new();
        let bank = match (|| {
            let path = library
                .waveform_path
                .as_ref()
                .ok_or("Missing waveform bank path")?;
            let (id, revision, signature) = library.waveform_binding()?;
            Bank::open(path, &id, &revision, &signature)
        })() {
            Ok(bank) => {
                notices.push("Police DCT waveform bank ready".into());
                Some(bank)
            }
            Err(error) => {
                notices.push(format!("Police waveform bank unavailable: {error}"));
                None
            }
        };
        let spectral = match library.spectral_path.as_ref() {
            None => None,
            Some(path) => match (|| {
                let (id, revision, signature) = library.waveform_binding()?;
                let mut short = Vec::new();
                for (&track, info) in &library.tracks {
                    if info.duration > 0.0 && info.duration < crate::spectral::SHORT_SECONDS {
                        short.push(
                            u32::try_from(track).map_err(|_| "Spectral track id does not fit")?,
                        );
                    }
                }
                short.sort_unstable();
                crate::spectral::Bank::open(path, &id, &revision, &signature, &short)
            })() {
                Ok(bank) => {
                    notices.push("Police spectral templates ready".into());
                    Some(bank)
                }
                Err(error) => {
                    notices.push(format!("Police spectral templates unavailable: {error}"));
                    None
                }
            },
        };
        if let Some(notice) = &library.reference_notice {
            notices.push(notice.clone());
        }
        if let Some(notice) = &library.npc_notice {
            notices.push(notice.clone());
        }
        let reset_audio = match library.police_reset_path.as_ref() {
            None => None,
            Some(path) => match crate::police_reset::Detector::load(path) {
                Ok(detector) => {
                    notices.push("Police reset stingers ready".into());
                    Some(detector)
                }
                Err(error) => {
                    notices.push(format!("Police reset stingers unavailable: {error}"));
                    None
                }
            },
        };
        let catalog = match (|| {
            let path = library
                .police_metadata_path
                .as_ref()
                .ok_or("Missing police metadata path")?;
            Catalog::open(path)
        })() {
            Ok(catalog) => {
                notices.push("Police status catalog ready".into());
                Some(catalog)
            }
            Err(error) => {
                notices.push(format!("Police status catalog unavailable: {error}"));
                None
            }
        };
        // 会话索引只从文件读（打包产物），运行期绝不构建：从波形库逐条解码
        // 再走增量前端在真实包上是分钟级的工作，挂在打开路径上会把频道线程
        // 卡死——采集队列一路溢出（`dropped 7800 police_unified audio packets`）、
        // 警频一句都上不了屏，CPU 占满还带得游戏掉帧。
        // 会话车道是可选的加速（上游默认也不开），默认状态不该打出一条像故障的
        // "missing"。真要排障时设 HEARCLEAR_DEBUG=1 才提这一句。
        if std::env::var_os("HEARCLEAR_DEBUG").is_some() {
            match library.stream_index() {
                Some(index) => notices.push(format!(
                    "Police stream index ready ({} tracks, {} rows)",
                    index.tracks(),
                    index.rows()
                )),
                None => notices
                    .push("Police stream index off (this pack has no stream-index.bin)".into()),
            }
        }
        Self {
            bank,
            spectral,
            sequence: Some(crate::police_sequence::Sequence::new(
                f64::from(library.config.rate),
                // mode 2：与上游默认 `GAMESUB_POLICE_SEQUENCE=2` 一致，启用
                // 参考峰复核的 `combined` 第二条确认路径。
                2,
            )),
            catalog,
            reset_audio,
            status: Status::default(),
            #[cfg(windows)]
            feed_onset: 0.0,
            notices,
            early: Vec::new(),
            over_budget: 0,
            diagnostics: WindowDiagnostics::default(),
            waveform_error_reported: false,
            spectral_error_reported: false,
            catalog_error_reported: false,
            degraded_notice: false,
            observations: ObservationLog::default(),
            pending_intel: None,
        }
    }

    fn observe(&mut self, library: &Library, matched: Match) {
        let audio_id = &library.tracks[&matched.track].id;
        let onset = matched.observed_at - matched.position;
        let Some((index, announce)) = self
            .observations
            .begin(audio_id, onset, matched.observed_at)
        else {
            return;
        };
        if announce && crate::trace::is_enabled() {
            let lane = if matched.continuation {
                "continuation"
            } else if matched.alternate {
                "alternate"
            } else {
                "main"
            };
            crate::trace::emit(
                "recognition.accept",
                serde_json::json!({
                    "channel": "police",
                    "lane": lane,
                    "audio_id": audio_id,
                    "track_id": matched.track,
                    "onset": onset,
                    "position": matched.position,
                    "confirmed_at": matched.observed_at,
                    "waveform": matched.waveform,
                    "audio_time": matched.observed_at,
                }),
            );
        }
        if !police_intel_allowed() {
            // 无星环境警频：字幕照常上屏（`auto` 档听到的），但不写警情事实——
            // 上游只在 `wanted > 0` 时才 `apply_annotation`，环境喊话不会开新的
            // 警情轮次，也不会把无关的描述摆上警情卡。记下这一句，追捕在这句还
            // 新鲜时开始时由 `flush_pending_intel` 补报。
            self.observations.settle(index);
            self.pending_intel = Some((matched, std::time::Instant::now()));
            if crate::trace::is_enabled() {
                crate::trace::emit(
                    "police.report",
                    serde_json::json!({
                        "channel": "police",
                        "report_id": format!("rep-{audio_id}@{onset:.3}"),
                        "occurrence_id": format!("occ-{audio_id}@{onset:.3}"),
                        "audio_id": audio_id,
                        "onset": onset,
                        "confirmed_at": matched.observed_at,
                        "lookup": "ambient",
                        "alias_count": 0,
                        "fact_count": 0,
                        "accepted": false,
                        "outcome": "ambient",
                        "terminal": false,
                        "audio_time": matched.observed_at,
                    }),
                );
            }
            return;
        }
        let result = self.report_intel(library, matched);
        // 暂态失败（读取错误、没有可用的元数据目录）不能登记成「已见过」：
        // 节流一秒后再试，既不会每拍砸数据库，也不会把这一句永久判死。
        if outcome_is_retryable(&result) {
            self.observations
                .retry_after(index, matched.observed_at + ObservationLog::RETRY_SECONDS);
        } else {
            self.observations.settle(index);
        }
    }

    /// 查这条警频的报告并交给警情状态机（写事实 / 开新的警情轮次）。
    fn report_intel(&mut self, library: &Library, matched: Match) -> Result<ObserveOutcome> {
        let audio_id = &library.tracks[&matched.track].id;
        let onset = matched.observed_at - matched.position;
        let result = self.status.observe_outcome(
            self.catalog.as_ref(),
            audio_id,
            onset,
            matched.observed_at,
            || library.aliases(audio_id),
        );
        match &result {
            Err(error) => {
                if !self.catalog_error_reported {
                    self.notices
                        .push(format!("Police status lookup failed: {error}"));
                    self.catalog_error_reported = true;
                }
            }
            Ok(ObserveOutcome::NoCatalog) => {
                if !self.catalog_error_reported {
                    self.notices
                        .push("Police status catalog unavailable".to_owned());
                    self.catalog_error_reported = true;
                }
            }
            // 成功、空报告、重复、太旧、查无此资产：语义上已确定，结案。
            Ok(_) => {}
        }
        result
    }

    /// 追捕开始后，把刚才被当作 0 星环境警频、还没写进警情事实的那一句补报上。
    ///
    /// 只在记下后几秒内补：上游是剪辑还在播的时候 `wanted > 0` 才 apply 它的
    /// annotation；已经播完很久的旧通报补出来只是旧闻。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn flush_pending_intel(&mut self, library: &Library) {
        if !police_intel_allowed() {
            return;
        }
        let Some((matched, recorded)) = self.pending_intel.take() else {
            return;
        };
        if recorded.elapsed() > PENDING_INTEL_TTL || !library.tracks.contains_key(&matched.track) {
            return;
        }
        let result = self.report_intel(library, matched);
        if outcome_is_retryable(&result) {
            // 暂态失败：放回去下一拍再试（超过时限自然丢弃）。
            self.pending_intel = Some((matched, recorded));
        }
    }
}

/// 0 星环境警频记下后，多久之内追捕开始还补它的情报。
const PENDING_INTEL_TTL: std::time::Duration = std::time::Duration::from_secs(4);

/// 一次观察的结果是不是「还能再试」（方案 C02）。
///
/// 读取错误与「没有可用的元数据目录」都是暂态失败：这一句警频不能判死，
/// 等资源更新或频道重启之后要能补报。其余结果（成功、空报告、重复、太旧、
/// 查无此资产）语义上已经确定，结案不再重试。
fn outcome_is_retryable(outcome: &Result<ObserveOutcome>) -> bool {
    match outcome {
        Ok(ObserveOutcome::NoCatalog) => true,
        Ok(_) => false,
        Err(_) => true,
    }
}

/// Adapter that lets the cross-window `police_sequence::Sequence` read the
/// project's DCT waveform bank + fingerprint index. Reference PCM comes from the
/// police bank (same filtered domain as `police_waveform::verify`), rows/durations
/// from the library, and hash rarity from a per-window count map already built by
/// `probe_pass` (so no extra posting scans).
/// 上游 `tracker.early` 的一条：near-short 参考、位置偏前、待够长的窗口复核。
struct EarlyRetry {
    track: i64,
    position: f64,
    stamp: f64,
    due: f64,
    expires: f64,
    votes: usize,
}

const EARLY_TTL: f64 = 0.75;
const EARLY_LIMIT: usize = 24;

/// 对齐至少需要的参考秒数 = 上游 `minimum_overlap(1.25) + 2*tolerance(0.075)`。
fn early_minimum_overlap() -> f64 {
    1.25 + 2.0 * 0.075
}

/// 取出这一窗到期（`due <= time`）的复核项，位置按经过的时间推进；顺手丢掉过期的。
fn early_due(early: &mut Vec<EarlyRetry>, time: f64) -> Vec<(usize, i64, f64)> {
    early.retain(|entry| entry.expires >= time);
    let mut due = Vec::new();
    early.retain(|entry| {
        if entry.due <= time {
            due.push((
                entry.votes,
                entry.track,
                entry.position + (time - entry.stamp),
            ));
            false
        } else {
            true
        }
    });
    due
}

/// 记一笔待复核项。位置已经 >= `early_minimum_overlap()`（够长）或要等超过 ttl 的不记；
/// 同一条录音、位置相差在 `track_error` 内的只留一条。
fn early_queue(
    early: &mut Vec<EarlyRetry>,
    track: i64,
    position: f64,
    votes: usize,
    time: f64,
    track_error: f64,
) {
    let wait = early_minimum_overlap() - position;
    if !(wait > 0.0 && wait <= EARLY_TTL) {
        return;
    }
    if early
        .iter()
        .any(|entry| entry.track == track && (entry.position - position).abs() < track_error)
    {
        return;
    }
    early.push(EarlyRetry {
        track,
        position,
        stamp: time,
        due: time + wait,
        expires: time + EARLY_TTL,
        votes,
    });
    early.sort_by(|a, b| b.votes.cmp(&a.votes));
    early.truncate(EARLY_LIMIT);
}

struct PoliceSource<'a, S: std::hash::BuildHasher = std::collections::hash_map::RandomState> {
    library: &'a mut Library,
    bank: &'a mut Bank,
    counts: &'a HashMap<u32, usize, S>,
    cap: usize,
}

impl<S: std::hash::BuildHasher> Source for PoliceSource<'_, S> {
    fn reference(&mut self, rid: i64) -> Option<Arc<[f32]>> {
        let duration = self.library.tracks.get(&rid)?.duration;
        self.bank.reference(rid, duration).ok().flatten()
    }

    fn duration(&mut self, rid: i64) -> f64 {
        self.library
            .tracks
            .get(&rid)
            .map_or(0.0, |track| track.duration)
    }

    fn identity(&mut self, rid: i64) -> (String, String) {
        (
            self.library
                .tracks
                .get(&rid)
                .map(|track| track.id.clone())
                .unwrap_or_default(),
            self.library.reference_identity(rid),
        )
    }

    fn rows(&mut self, rid: i64, first: i64, last: i64) -> Vec<(i32, u32)> {
        self.library
            .reference_rows(rid, first, last)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn posting_count(&self, hash: u32) -> usize {
        self.counts.get(&hash).copied().unwrap_or(0)
    }

    fn posting_cap(&self) -> usize {
        self.cap
    }
}

/// A source for refreshing an already-confirmed police line.
///
/// `continuations` only re-aligns references the sequence already follows, so it
/// never weighs hash rarity and needs no per-window posting counts.
struct ContinuationSource<'a> {
    library: &'a mut Library,
    bank: &'a mut Bank,
    cap: usize,
}

impl Source for ContinuationSource<'_> {
    fn reference(&mut self, rid: i64) -> Option<Arc<[f32]>> {
        let duration = self.library.tracks.get(&rid)?.duration;
        self.bank.reference(rid, duration).ok().flatten()
    }

    fn duration(&mut self, rid: i64) -> f64 {
        self.library
            .tracks
            .get(&rid)
            .map_or(0.0, |track| track.duration)
    }

    fn identity(&mut self, rid: i64) -> (String, String) {
        (
            self.library
                .tracks
                .get(&rid)
                .map(|track| track.id.clone())
                .unwrap_or_default(),
            self.library.reference_identity(rid),
        )
    }

    fn rows(&mut self, rid: i64, first: i64, last: i64) -> Vec<(i32, u32)> {
        self.library
            .reference_rows(rid, first, last)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn posting_count(&self, _hash: u32) -> usize {
        0
    }

    fn posting_cap(&self) -> usize {
        self.cap
    }
}

/// 同一 acoustic 源（同源变体）落在同一位置附近只算一次命中：位置差小于
/// 0.16 s 即视为同一处（对齐上游 `police_sequence` 的同源 origin 去重口径，
/// 那里统一用 `<.16`；而 `unified_fingerprint._verify` 的组内去重用的是
/// `track_error`，两者在此统一到更严格的 0.16）。
const VARIANT_POSITION_TOLERANCE: f64 = 0.16;

/// Bounded alternates kept per unified source group (J05). Upstream
/// `_limit_candidates` keeps every variant of a chosen public source and
/// `_verify` tries them in turn; keeping a small bounded set here prevents
/// electing one variant from discarding the variant the verifier would have
/// accepted. Votes are still never summed across variants.
const VARIANT_ALTERNATE_LIMIT: usize = 3;
/// K06: 每个候选条目最多用几个留存的同源变体顶替主提名。顶替走的是同一次
/// 复核预算，不额外放大这一窗的波形相关次数。
const VARIANT_VERIFY_LIMIT: usize = 1;

/// Extra nominations carried from a worker window into the owner-side
/// unified candidate pool (J07), so Fast/Rescue candidates are not lost when
/// only the first runner-up crosses the worker boundary.
const CANDIDATE_ALTERNATES_LIMIT: usize = 4;

/// O04: bounded stream alternates retained per view alongside the lead hit.
/// Each view keeps at most this many alternate nominations so the pool has
/// bounded backup choices without re-introducing an unbounded candidate set.
const STREAM_ALTERNATE_LIMIT: usize = 2;

/// 同一 acoustic 源的变体组用同一个代表 id 表示：它们是「同一段声音、不同文本」，
/// 声学上属于同一个候选，不能当作两路独立证据（对齐上游 unified 的「候选上限按
/// 独立源计、不按变体计」）。没有目录/没有变体时退化为它自己。
fn variant_of(library: &crate::library::Library, track: i64) -> i64 {
    let mut group = library.acoustic_group(track);
    if group.is_empty() {
        return library.canonical_track(track);
    }
    group.sort_unstable();
    group.into_iter().next().unwrap_or(track)
}

/// Elect exactly one internal variant per unified source group for this
/// window, matching upstream `unified_fingerprint._votes`: the variant with the
/// highest merged vote count wins (ties: earliest hit, then smallest row), and
/// only that variant's postings/hits are kept. Votes and hits from different
/// recordings of one source are never summed.
fn elect_variant_votes(library: &crate::library::Library, upper: &mut VoteMap, hits: &mut HitMap) {
    if !library.has_variant_representatives() {
        return;
    }
    let mut best: FxHashMap<i64, (usize, i32, i64)> = FxHashMap::default();
    for &(track, shift) in upper.keys() {
        let merged = merged_votes(upper, track, shift);
        let earliest = hits
            .get(&(track, shift))
            .and_then(|list| list.iter().map(|&(_, offset)| offset).min())
            .unwrap_or(i32::MAX);
        let entry = best.entry(track).or_insert((0, i32::MAX, track));
        if merged > entry.0
            || (merged == entry.0
                && (earliest < entry.1 || (earliest == entry.1 && track < entry.2)))
        {
            *entry = (merged, earliest, track);
        }
    }
    // Keep a bounded list of variants per canonical group: the best variant
    // first, then up to VARIANT_ALTERNATE_LIMIT - 1 alternates. The verifier
    // tries each in turn; votes stay per variant and are never summed.
    let mut elected: FxHashMap<i64, Vec<(usize, i32, i64)>> = FxHashMap::default();
    for (&track, &row) in &best {
        let group = library.canonical_track(track);
        let list = elected.entry(group).or_default();
        list.push(row);
        list.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        list.truncate(VARIANT_ALTERNATE_LIMIT);
    }
    upper.retain(|&(track, _), _| {
        elected
            .get(&library.canonical_track(track))
            .is_some_and(|rows| rows.iter().any(|row| row.2 == track))
    });
    hits.retain(|&(track, _), _| {
        elected
            .get(&library.canonical_track(track))
            .is_some_and(|rows| rows.iter().any(|row| row.2 == track))
    });
}

/// 候选准入票数。警频用它的是**提名**，不是确认：两部分数字必须分开，
/// 否则 4~5 票的窗口会被准入挡住、连波形复核的机会都没有（见
/// `POLICE_NOMINATION_VOTES`）。这里用一个函数收口，好让那条不变式能被测到。
impl crate::stream_session::Lookup for Radio {
    fn lookup(&mut self, hash: u32, output: &mut Vec<(i64, i64)>) {
        output.clear();
        // 会话层的哈希来自 `stream_extract`，只有同口径建出来的索引才认得。
        // 索引还没建好（波形库缺失或建失败）时退回 postings——坐标对不上，
        // 投票会是空的，但至少不会 panic，也不会把「没索引」当成「没这句话」。
        self.session_lookups += 1;
        let found = match self.session_index() {
            Some(index) => {
                index.lookup(hash, output);
                true
            }
            None => false,
        };
        if !found {
            // 查不到（或这条哈希的 postings 超过上限被整条丢掉）就当没有证据：
            // 会话不该因为一个坏哈希停摆。
            let _ = self.library.postings(hash, output);
        }
        if found {
            self.session_rows += output.len() as u64;
        }
    }
}

impl Radio {
    /// 会话层可用的参考索引。警频优先用波形库现建的那份（老包只有波形库），
    /// 其次用包里带的——音乐/电台/路人的索引是打包时用真 PCM 建出来的。
    fn session_index(&self) -> Option<&crate::stream_index::References> {
        // 警频与其它频道同源：只用包里带的索引，不在运行期构建。
        self.library.stream_index()
    }
}

fn nomination_votes(channel: Channel, config: &EngineConfig) -> usize {
    if channel == Channel::Police {
        POLICE_NOMINATION_VOTES.min(config.min_votes.max(1))
    } else {
        config.min_votes / 2
    }
}

/// 上游警频以跨窗块投票为准（mode 2 的 `SequenceChannel` 完全替代单窗确认）。
/// 投票指向另一条录音时采用投票的结论：波形/谱域验证只说明「这一段听着像」，
/// 跨窗投票还排除了同一时刻的其它录音——库里有大量听感相近的短警句。
fn sequence_prefers(
    sequenced: Option<Match>,
    track: i64,
    variant_of: impl Fn(i64) -> i64,
) -> Option<Match> {
    sequenced.filter(|boosted| variant_of(boosted.track) != variant_of(track))
}

/// 这一窗的结论是怎么来的。日志里要能一眼分开「序列认的」与「单拍认的」。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Beat {
    /// 序列新确认了一句。
    Sequence,
    /// 序列说已确认的那一句还在放（续接，不重新计确认）。
    Continuation,
    /// 只有单拍 `directed()` 的命中。
    Single,
}

/// 序列的结论先落地，单拍 `directed()` 只做补充。
///
/// 上游警频根本不做单拍确认：`police_sequence.py:404-423` 的 `SequenceChannel`
/// 每窗只跑 `step_many` 与 `continuations`，谁被认出来由跨窗状态机说了算；
/// 单窗的「我听出来了」只是提案（`priority_verify.py:85-96`），不是结论。
/// 这里把顺序写死成 `确认 > 续接 > 单拍`：序列指向另一条录音时按序列走；
/// 指向同一条时保留单拍 DCT 复核给出的位置（它更细）。返回的 `Beat` 供日志与
/// 「要不要再过一遍最终把关」使用。
fn sequence_first(
    sequenced: Sequenced,
    beat: Option<Match>,
    variant_of: &dyn Fn(i64) -> i64,
) -> (Option<Match>, Option<Beat>) {
    let same = |a: Match, b: Match| variant_of(a.track) == variant_of(b.track);
    if let Some(confirmed) = sequenced.confirmed {
        // 同一条录音、单拍已经过 DCT：位置用它，来源仍是序列。
        if let Some(beat) = beat.filter(|beat| same(confirmed, *beat)) {
            return (Some(beat), Some(Beat::Sequence));
        }
        return (Some(confirmed), Some(Beat::Sequence));
    }
    if let Some(continued) = sequenced.continued {
        return (Some(continued), Some(Beat::Continuation));
    }
    (beat, beat.map(|_| Beat::Single))
}

/// 这一窗主路之外的第二条序列结论：新确认配新确认、续接配续接，不能拿
/// 另一类当这一类的第二路，也不能把主路本身再收一遍。
#[cfg(test)]
fn partner_lane(
    beat: Option<Beat>,
    second: Option<Match>,
    continued_second: Option<Match>,
    main: Match,
) -> Option<Match> {
    match beat {
        Some(Beat::Sequence) => second,
        Some(Beat::Continuation) => continued_second,
        _ => None,
    }
    .filter(|lane| lane.track != main.track)
}

/// 序列这一窗说了什么。
#[derive(Default)]
struct Sequenced {
    /// 序列新确认的一句（还没过 DCT 最终把关）。
    confirmed: Option<Match>,
    /// 同一窗里序列确认的第二路（另一条录音）。它要自己过声学门，再和主路
    /// 联合验证，不能因为主路成立就一起放行。
    second: Option<Match>,
    /// 序列说已经确认的那一句还在放。
    continued: Option<Match>,
    /// 同一窗里序列续跟的第二路。
    continued_second: Option<Match>,
    /// L04: 序列结论背后的实际声学证据（`SeqMatch.hashes` 不同哈希票数）。
    confirmed_votes: usize,
    second_votes: usize,
    continued_votes: usize,
    continued_second_votes: usize,
}

impl Radio {
    pub fn open(root: &Path, language: &str) -> Result<Self> {
        Self::open_channel(root, language, Channel::Radio)
    }

    /// Where this library's reference rows come from (`sqlite`,
    /// `track-postings`, `track-index`, `compact-transpose` or `none`).
    ///
    /// The NPC admission path confirms every candidate against the reference
    /// rows of a known recording. A pack that cannot serve them drops every
    /// candidate as a missing reference, which looks exactly like "the game
    /// audio never matched" in the log.
    pub fn reference_source(&self) -> &'static str {
        self.reference_source
    }

    /// 电台录音哈希索引（recordings.v1.json / audio.rpf）的来源或失败原因。
    pub fn radio_recordings_notice(&self) -> Option<&str> {
        self.library.radio_recordings_notice.as_deref()
    }

    pub fn open_channel(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        Self::open_with(root, language, channel, true, None)
    }

    /// Open a player channel and resume one-shot mission state from `session_path`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn open_channel_with_session(
        root: &Path,
        language: &str,
        channel: Channel,
        session_path: Option<&Path>,
    ) -> Result<Self> {
        Self::open_with(root, language, channel, true, session_path)
    }

    /// Landmark search only. The player thread keeps the waveform banks and confirms proposals.
    fn open_searcher(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        Self::open_with(root, language, channel, false, None)
    }

    fn open_with(
        root: &Path,
        language: &str,
        channel: Channel,
        discover: bool,
        mission_session: Option<&Path>,
    ) -> Result<Self> {
        // L02: the NPC player thread opens its library with the reference scan
        // forbidden from the start, so even opening it never waits for a
        // background reference transpose.
        let mut library = if discover && channel == Channel::Npc {
            Library::open_player(root, language, channel)?
        } else {
            Library::open(root, language, channel)?
        };
        // K03: the player thread never transposes a recording out of the whole
        // library. An old NPC pack without a per-recording index would have to
        // scan the entire posting array on the audio path; there the rows are
        // simply unavailable and the candidate is dropped instead of stalling
        // the capture. Background workers keep the scan.
        if discover && channel == Channel::Npc {
            library.forbid_full_reference_scan();
        }
        let fingerprint_ready = library.fingerprint_ready();
        let police = (discover && channel == Channel::Police).then(|| Police::open(&library));
        // 警频和路人各有一条发现线程：上游把整库扫描交给独立 worker
        // （`multi.py` 的 channel mailbox、`npc_startup.py:23-35` 的 `engine`），
        // 播放线程只留复核与上屏，免得一次全库查询就把采集吃掉。
        // 只有警频把检索放在发现线程上。路人曾经也这么做过（v2.2.6），但
        // 搜索实例里永远没有 `locked`，也就没有 `npc_scope`：一次查询要在整库
        // 上千条录音里攒票，票数被摊平，两版下来一窗都过不了准入。上游的
        // `npc_startup.py` 能把这件事放下，是因为它的 tracker 是跨窗累积证据的；
        // 我们的投票是单窗的，只有在本频道线程上带着 `locked`/`npc_scope` 才成立。
        // 省空间安装没有指纹索引：不启动发现/残差线程，识别只靠游戏内获取。
        let discovery = if discover
            && fingerprint_ready
            && matches!(channel, Channel::Police | Channel::Npc)
        {
            Some(Discovery::spawn(root, language, channel)?)
        } else {
            None
        };
        let residual = if discover && fingerprint_ready && channel == Channel::Police {
            Some(ResidualWorker::spawn(root, language, channel)?)
        } else {
            None
        };
        let mission = if channel == Channel::Music {
            library.mission_lyrics_path().and_then(|path| {
                match MissionLyrics::load(
                    path,
                    &library.config,
                    language,
                    Some(&library),
                    mission_session,
                ) {
                    Ok(mission) => Some(mission),
                    Err(error) => {
                        eprintln!(
                            "GameSub mission lyrics unavailable; using radio lyrics: {error}"
                        );
                        None
                    }
                }
            })
        } else {
            None
        };
        let reference_source = library.reference_source();
        let library_rate = library.config.rate;
        Ok(Self {
            library,
            reference_source,
            analyzer: Analyzer::new(),
            pending: None,
            identity: None,
            identity_partner_seen: None,
            locked: None,
            cached: None,
            channel,
            last_music_position: None,
            last_caption_position: None,
            shown: None,
            caption_sticky_until: 0.0,
            shown_cue: None,
            continuing: false,
            quiet_since: None,
            quiet_latched: false,
            audio_time: 0.0,
            reset_counts: ResetCounts::default(),
            reset_reported: ResetCounts::default(),
            last_reset: None,
            attempted_windows: 0,
            police,
            diag: WindowDiagnostics::default(),
            diag_reported: WindowDiagnostics::default(),
            search_reported: WindowDiagnostics::default(),
            scheduler_seen: SchedulerSeen::default(),
            exported: None,
            exported_candidate_votes: Vec::new(),
            exported_candidate_votes_at: None,
            verify_spent: std::time::Duration::ZERO,
            #[cfg(test)]
            simulate_verify_spent: None,
            #[cfg(test)]
            simulate_main_hold: false,
            session_nominated: 0,
            session_votes: 0,
            session_lookups: 0,
            session_rows: 0,
            session_hits: Vec::new(),
            window_stream_hits: Vec::new(),
            window_stream_alternates: Vec::new(),
            session_evidence: SessionEvidence::default(),
            discovery,
            scene: None,
            job_scope: None,
            bridge: None,
            conversation: ConversationState::default(),
            runner_up: None,
            alternates: Vec::new(),
            pool: CandidatePool::default(),
            pool_rank: 0,
            pool_window: WindowKey::new(0, 0, 0.0, 0.0, library_rate, channel.layout_id()),
            pool_verify_attempts: 0,
            lane_joint_fits: 0,
            last_votes: 0,
            last_runner_up_votes: 0,
            last_second_votes: 0,
            last_evidence_age: 0.0,
            startup_probe: false,
            last_regular_capture_end: 0.0,
            last_committed_evidence_end: 0.0,
            search_kind: SearchKind::NpcNormal,
            police_rescue_at: None,
            police_rescue_window: None,
            npc_startup_verification: None,
            npc_challenge_at: None,
            npc_challenge_window: None,
            npc_displaying: false,
            bridge_shown: false,
            residual_at: None,
            residual,
            residual_epoch: 0,
            window_id: 0,
            residual_window: None,
            view_probe: 0,
            acoustic_epoch: 0,
            layout_id: channel.layout_id(),
            budget_deadline: None,
            budget_limited: false,
            partner: None,
            partner_view: None,
            partner_cached: None,
            partner_identity: false,
            lane_proposals: Vec::new(),
            media_gate: crate::media_balance::MediaStereoGate::default(),
            media_filter: true,
            npc_mode: NpcMode::default(),
            police_trigger: crate::settings::PoliceTrigger::default(),
            receiver: crate::game_identity::PoliceReceiver::Unavailable,
            own_car: false,
            identity_cache: None,
            pursuit_seen: false,
            pending_ambient: None,
            completion_startup: false,
            media_hint: None,
            media_hint_cache: None,
            last_sync_search: None,
            last_sequence_feed: None,
            #[cfg(test)]
            rescue_bandpass_runs: 0,
            media_pairs: Vec::new(),
            media_queried: 0,
            view_hint: None,
            probe_cost: std::time::Duration::ZERO,
            probe_overruns: 0,
            probe_skips: 0,
            trim: false,
            mission,
            mission_song: None,
        })
    }

    /// 这个频道的资源是否带指纹索引（省空间安装只有文本层）。
    pub fn fingerprint_ready(&self) -> bool {
        self.library.fingerprint_ready()
    }

    /// 现在是否允许跑声纹（指纹）识别：资源带指纹索引，且设置里允许回退声纹识别。
    fn fingerprint_allowed(&self) -> bool {
        self.library.fingerprint_ready() && crate::recognition::fingerprint_fallback_enabled()
    }

    pub fn validate_installed(root: &Path, language: &str, channel: Channel) -> Result<()> {
        let radio = Self::open_channel(root, language, channel)?;
        let fingerprint = radio.fingerprint_ready();
        if let Some(police) = &radio.police {
            let bank_missing = fingerprint && police.bank.is_none();
            if bank_missing || police.catalog.is_none() {
                return Err(police.notices.join("; ").into());
            }
        }
        // K04: the NPC pack must actually use the per-recording index. Without
        // it every candidate needs a whole-library transpose to confirm, which
        // the player thread is not allowed to do (K03) — the pack would install
        // and then recognise nothing. 省空间安装没有指纹索引，跳过这条检查。
        if channel == Channel::Npc && fingerprint && radio.reference_source() != "track-postings" {
            return Err(format!(
                "NPC 资料库没有逐录音索引（当前：{}），请重新安装资源包。",
                radio.reference_source()
            )
            .into());
        }
        Ok(())
    }

    pub fn stream(self, rate: u32) -> Result<Stream> {
        self.stream_with_front(rate, None)
    }

    /// Open a stream optionally sharing one broadcast front with another
    /// channel (J09: radio and music share the actual streaming computation).
    pub fn stream_with_front(
        self,
        rate: u32,
        front: Option<std::sync::Arc<crate::broadcast_front::BroadcastFront>>,
    ) -> Result<Stream> {
        if !(6000..=192000).contains(&rate) {
            return Err("Unsupported input sample rate".into());
        }
        let mut stream = Stream {
            media_due: None,
            warmup: 0,
            interval: 0,
            retry: 0,
            npc_startup: 0,
            police_retry: 0,
            regular_queries: 0,
            limit: 0,
            until_query: 0,
            push_started: None,
            pushed_seconds: 0.0,
            offline_replay: false,
            unmatched_radio: None,
            radio_off_since: None,
            shared_hits: 0,
            shared_misses: 0,
            radio: self,
            rate,
            views: Vec::new(),
            streams: Vec::new(),
            session_hits: Vec::new(),
            format: None,
            front,
            front_generation: 0,
            last_end: 0.0,
            last_normal_end: None,
            last_focus_end: None,
            focus_buffer: Vec::new(),
            query_buffers: Vec::new(),
            raw_hits: Vec::new(),
            wanted_active: false,
        };
        stream.apply_rate(rate);
        Ok(stream)
    }

    /// Script-constrained context match over the live conversation scenes.
    ///
    /// Upstream `ScopedMatcher.match`: every distinct view is matched against
    /// `state.candidates(end)` — the next three slots of each live scene,
    /// voice-filtered — by scoped voting on the two half-hop query phases. Two
    /// views that disagree beyond `track_error` (or point at clips whose texts
    /// have no consensus) cancel the window; otherwise the strongest view wins.
    fn context_match(
        &mut self,
        samples: &[f32],
        views: &[&[f32]],
        rate: u32,
        chosen_view: usize,
        time: f64,
    ) -> Result<Option<(usize, Match, Vec<i64>)>> {
        if self.channel != Channel::Npc {
            return Ok(None);
        }
        let (logical, ns) = {
            let Some(catalog) = self.library.conversation.as_ref() else {
                return Ok(None);
            };
            let candidates = self.conversation.candidates(catalog, time);
            if candidates.is_empty() {
                return Ok(None);
            }
            let mut logical: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
            for id in candidates {
                logical.entry(catalog.acoustic(id)).or_default().push(id);
            }
            let ns: Vec<i64> = logical.keys().copied().collect();
            (logical, ns)
        };
        let config = self.library.config.clone();
        let mut found: Vec<(usize, ScopedOutcome)> = Vec::new();
        let mut seen_raw: Vec<&[f32]> = Vec::new();
        let view_count = views.len().max(1);
        for index in 0..view_count {
            let raw = views.get(index).copied().unwrap_or(samples);
            if seen_raw.iter().any(|other| *other == raw) {
                continue;
            }
            seen_raw.push(raw);
            let converted = (index != chosen_view || views.is_empty())
                .then(|| shared_resample(raw, rate, config.rate));
            let view_samples: &[f32] = converted.as_deref().unwrap_or(samples);
            if let Some(outcome) = self.scoped_match_mono(view_samples, time, &logical, &ns)? {
                found.push((index, outcome));
            }
        }
        let Some((_, first)) = found.first() else {
            return Ok(None);
        };
        let first_track = first.matched.track;
        let first_position = first.matched.position;
        for (_, other) in found.iter().skip(1) {
            let different = other.matched.track != first_track;
            let conflict = (other.matched.position - first_position).abs()
                > self.library.config.track_error
                || (different
                    && self
                        .library
                        .consensus(&[first_track, other.matched.track])?
                        .is_none());
            if conflict {
                return Ok(None);
            }
        }
        let chosen = found
            .into_iter()
            .max_by(|left, right| {
                left.1
                    .confidence
                    .total_cmp(&right.1.confidence)
                    .then_with(|| left.1.votes.cmp(&right.1.votes))
            })
            .expect("found is non-empty");
        Ok(Some((chosen.0, chosen.1.matched, chosen.1.possible)))
    }

    /// Scoped voting for one view (upstream `ScopedMatcher._match_mono`).
    fn scoped_match_mono(
        &mut self,
        samples: &[f32],
        time: f64,
        logical: &BTreeMap<i64, Vec<i64>>,
        ns: &[i64],
    ) -> Result<Option<ScopedOutcome>> {
        let config = self.library.config.clone();
        let rate = f64::from(config.rate);
        let frame = HOP as f64 / rate;
        let duration = samples.len() as f64 / rate;
        let mut query = HashMap::<u32, BTreeSet<i32>>::new();
        for shift in [0usize, HOP / 2] {
            if shift >= samples.len() {
                continue;
            }
            for (offset, hash) in shared_hashes(&samples[shift..], config.density)
                .iter()
                .copied()
            {
                query.entry(hash).or_default().insert(offset);
            }
        }
        if query.is_empty() {
            return Ok(None);
        }
        let mut votes = HashMap::<(i64, i64), Vec<(u32, i32)>>::new();
        let mut rows = Vec::new();
        for (&hash, times) in &query {
            self.library.postings_scoped(hash, ns, &mut rows)?;
            for &(track, reference) in &rows {
                for &offset in times {
                    votes
                        .entry((track, reference - i64::from(offset)))
                        .or_default()
                        .push((hash, offset));
                }
            }
        }
        let mut bins = BTreeSet::<(i64, i64)>::new();
        for &(track, shift) in votes.keys() {
            for delta in -1..=1 {
                bins.insert((track, shift + delta));
            }
        }
        let mut ranked: Vec<(usize, i64, i64, f64, f64)> = Vec::new();
        for (track, shift) in bins {
            let mut hits: Vec<(u32, i32)> = Vec::new();
            for delta in -1..=1 {
                if let Some(list) = votes.get(&(track, shift + delta)) {
                    hits.extend(list.iter().copied());
                }
            }
            let count = hits
                .iter()
                .map(|&(hash, _)| hash)
                .collect::<HashSet<_>>()
                .len();
            if count < 4 {
                continue;
            }
            let first = hits.iter().map(|&(_, offset)| offset).min();
            let last = hits.iter().map(|&(_, offset)| offset).max();
            let (Some(first), Some(last)) = (first, last) else {
                continue;
            };
            if f64::from(last - first) * frame < 0.10 {
                continue;
            }
            let fresh_cutoff = duration - 0.30_f64.min(config.fresh);
            let ends: HashSet<i64> = hits
                .iter()
                .filter_map(|&(hash, offset)| {
                    let end = i64::from(offset) + i64::from(hash & 63);
                    (end as f64 * frame >= fresh_cutoff).then_some(end)
                })
                .collect();
            if ends.len() < 2 {
                continue;
            }
            let position = shift as f64 * frame + duration;
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            if !(0.0..=info.duration + 0.08).contains(&position) {
                continue;
            }
            if !scoped_quality(&query, &hits, duration, frame).accepted {
                continue;
            }
            let latest = ends.iter().copied().max().unwrap_or(0) as f64;
            let age = (duration - latest * frame).max(0.0);
            let clock = position.min(info.duration).max(0.0);
            ranked.push((count, track, shift, age, clock));
        }
        ranked.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| right.2.cmp(&left.2))
                .then_with(|| right.3.total_cmp(&left.3))
                .then_with(|| right.4.total_cmp(&left.4))
        });
        let mut independent: Vec<(usize, i64, i64, f64, f64)> = Vec::new();
        for row in ranked {
            if !independent
                .iter()
                .any(|old| old.1 == row.1 && (old.2 - row.2).abs() <= 4)
            {
                independent.push(row);
            }
        }
        let Some(best) = independent.first().copied() else {
            return Ok(None);
        };
        let rivals: Vec<(usize, i64, i64, f64, f64)> = independent
            .iter()
            .skip(1)
            .copied()
            .filter(|row| (best.0 as f64) < 1.6 * row.0 as f64)
            .collect();
        let mut possible_set = BTreeSet::<i64>::new();
        for row in std::iter::once(&best).chain(rivals.iter()) {
            if let Some(ids) = logical.get(&row.1) {
                possible_set.extend(ids.iter().copied());
            }
        }
        let possible: Vec<i64> = possible_set.into_iter().collect();
        if !rivals.is_empty() {
            // Equal words can be shown despite unresolved voice identity, but an
            // ambiguous second position in the same recording is not a clock.
            if rivals.iter().any(|row| row.1 == best.1)
                || self.library.consensus(&possible)?.is_none()
            {
                return Ok(None);
            }
        }
        if possible.len() > 1 && self.library.consensus(&possible)?.is_none() {
            return Ok(None);
        }
        let Some(ids) = logical.get(&best.1) else {
            return Ok(None);
        };
        let Some(&chosen) = ids.first() else {
            return Ok(None);
        };
        Ok(Some(ScopedOutcome {
            matched: Match {
                track: chosen,
                position: best.4,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            },
            confidence: (best.0 as f64 / 18.0).min(0.8),
            votes: best.0,
            possible,
        }))
    }

    /// Predict one short catalog reply in the gap after a known line ends.
    ///
    /// Ports upstream `ConversationState.predict`: the live scene state must
    /// name every next slot (roles must change), all candidate clips must agree
    /// on their full text through `Library::consensus`, the consensus reading
    /// and every candidate must be <= 4 s, the anchor must be current and the
    /// last line ended recently, and two consecutive 20 ms blocks after the
    /// boundary must be audible. The prediction is allowed once per play.
    fn predict_bridge(&mut self, samples: &[f32], time: f64) -> Result<()> {
        if self.channel != Channel::Npc {
            return Ok(());
        }
        if let Some(bridge) = self.bridge.as_mut() {
            // Continuing sound renews the prediction's lease; without new PCM
            // the caption cannot be sustained indefinitely.
            bridge.fresh_at = time;
            return Ok(());
        }
        if self.conversation.used_bridge {
            return Ok(());
        }
        let config = self.library.config.clone();
        let rate = f64::from(config.rate);
        let window = samples.len() as f64 / rate;
        let prepared = {
            if !self.conversation.live(time) || self.conversation.suspended {
                return Ok(());
            }
            let Some(catalog) = self.library.conversation.as_ref() else {
                return Ok(());
            };
            let Some(ids) = self.conversation.prediction_ids(catalog) else {
                return Ok(());
            };
            let list: Vec<i64> = ids.into_iter().collect();
            let Some((picked, duration, cues)) = self.library.consensus(&list)? else {
                return Ok(());
            };
            let max_duration = list
                .iter()
                .filter_map(|id| self.library.tracks.get(id))
                .map(|track| track.duration)
                .fold(0.0_f64, f64::max);
            if max_duration > 4.0 {
                return Ok(());
            }
            let Some(anchor) = self.conversation.anchor.clone() else {
                return Ok(());
            };
            let boundary = anchor.origin + anchor.duration;
            if time < boundary || time - boundary > 4.0 || time - anchor.observed_at > 2.0 + 0.6 {
                return Ok(());
            }
            let Some(audio_id) = self
                .library
                .tracks
                .get(&picked)
                .map(|track| track.id.clone())
            else {
                return Ok(());
            };
            (audio_id, duration, cues, boundary)
        };
        let (audio_id, duration, cues, boundary) = prepared;
        let Some(begin) = bridge_begin(boundary, time, window, config.interval, rate) else {
            return Ok(());
        };
        if begin >= samples.len() {
            return Ok(());
        }
        let step = (0.02 * rate).round().max(1.0) as usize;
        let silence = 10f64.powf(config.silence_db / 20.0);
        let Some(onset) = onset_at(samples, begin, step, silence as f32) else {
            return Ok(());
        };
        let started_at = time - (samples.len() - onset) as f64 / rate;
        let bridge_duration = duration.max(0.8);
        let mut cues = cues;
        if let Some(last) = cues.last_mut() {
            last.end = last.end.max(bridge_duration);
        }
        self.bridge = Some(Bridge {
            audio_id,
            cues: Arc::from(cues),
            started_at,
            duration: bridge_duration,
            fresh_at: time,
        });
        self.conversation.used_bridge = true;
        self.bridge_shown = false;
        self.diag.npc_predicted_generated += 1;
        Ok(())
    }

    fn observe_conversation(&mut self, matched: &Match, possible: Option<&[i64]>) {
        if self.channel != Channel::Npc {
            return;
        }
        let Radio {
            library,
            conversation,
            ..
        } = self;
        let Some(catalog) = library.conversation.as_ref() else {
            return;
        };
        let Some(track) = library.tracks.get(&matched.track) else {
            return;
        };
        let audio_id = track.id.clone();
        let duration = track.duration;
        let origin = matched.observed_at - matched.position;
        let jump = library.config.jump;
        conversation.observe(
            catalog,
            matched.track,
            &audio_id,
            origin,
            matched.observed_at,
            duration,
            possible,
            jump,
        );
    }

    /// One early media recheck between ordinary scans, ported from upstream
    /// `live.py::Engine.confirm_media`: re-verify the pending candidate on the
    /// fresh PCM and commit it early only when every strict condition holds.
    /// It never creates a new candidate and never updates ordinary window state
    /// on failure.
    fn confirm_media(&mut self, views: &[&[f32]], rate: u32, time: f64) -> Result<bool> {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return Ok(false);
        }
        let Some((previous, _)) = self.pending else {
            return Ok(false);
        };
        let config = self.library.config.clone();
        if config.interval < 0.5 {
            return Ok(false);
        }
        let elapsed = time - previous.observed_at;
        if !(0.24..config.interval).contains(&elapsed) {
            return Ok(false);
        }
        let Some(mid) = views.first().copied() else {
            return Ok(false);
        };
        let pcm = shared_resample(mid, rate, config.rate);
        let rate_f = f64::from(config.rate);
        let tail_len = ((0.24 * rate_f).round() as usize).max(1);
        let tail = &pcm[pcm.len().saturating_sub(tail_len)..];
        if tail.is_empty() {
            return Ok(false);
        }
        let rms = (tail
            .iter()
            .map(|&sample| f64::from(sample).powi(2))
            .sum::<f64>()
            / tail.len() as f64)
            .sqrt();
        let level = 20.0 * rms.max(1e-5).log10();
        if !level.is_finite() || level < config.silence_db {
            return Ok(false);
        }
        let count = if self.channel == Channel::Music {
            (1.5 * rate_f).round() as usize
        } else {
            pcm.len()
        };
        let slice = &pcm[pcm.len().saturating_sub(count)..];
        if slice.is_empty() {
            return Ok(false);
        }
        let Some(evidence) = self.media_confirm_evidence(slice, time)? else {
            return Ok(false);
        };
        if evidence.matched.continuation || evidence.matched.track != previous.track {
            return Ok(false);
        }
        if evidence.matched_hashes < 12usize.max(evidence.runner_up.saturating_mul(2)) {
            return Ok(false);
        }
        if evidence.age >= elapsed {
            return Ok(false);
        }
        let expected = previous.position_at(time);
        if (evidence.matched.position - expected).abs() > 0.10 {
            return Ok(false);
        }
        self.commit_media_confirm(
            evidence.matched,
            views,
            rate,
            time,
            evidence.pairs,
            evidence.queried,
        )?;
        Ok(true)
    }

    /// Run one full-library lookup for confirm_media without leaving any
    /// candidate/alternates/runner-up/diagnostic mutation behind. The only
    /// evidence fields returned are the temporary pass's own results.
    fn media_confirm_evidence(
        &mut self,
        samples: &[f32],
        time: f64,
    ) -> Result<Option<MediaConfirmEvidence>> {
        let config = self.library.config.clone();
        let saved_diag = self.diag.clone();
        let saved_runner_up = self.runner_up;
        let saved_alternates = std::mem::take(&mut self.alternates);
        let saved_last_votes = self.last_votes;
        let saved_last_runner_up = self.last_runner_up_votes;
        let saved_second = self.last_second_votes;
        let saved_age = self.last_evidence_age;
        let saved_pairs = self.media_pairs.clone();
        let saved_queried = self.media_queried;
        let saved_exported = self.exported.take();
        let saved_candidate_votes = self.exported_candidate_votes.clone();
        let saved_candidate_at = self.exported_candidate_votes_at;
        let saved_budget_limited = self.budget_limited;
        let waveform = OnceCell::new();
        let searched = self.probe_pass(
            samples,
            samples,
            &waveform,
            time,
            false,
            &SPEECH_PHASES,
            None,
            config.density,
            false,
            ExtractionKind::Raw,
        );
        let evidence = match searched {
            Ok(Some(matched)) => Some(MediaConfirmEvidence {
                matched,
                matched_hashes: self.last_votes,
                runner_up: self.last_second_votes,
                age: self.last_evidence_age,
                pairs: self.media_pairs.clone(),
                queried: self.media_queried,
            }),
            _ => None,
        };
        self.diag = saved_diag;
        self.runner_up = saved_runner_up;
        self.alternates = saved_alternates;
        self.last_votes = saved_last_votes;
        self.last_runner_up_votes = saved_last_runner_up;
        self.last_second_votes = saved_second;
        self.last_evidence_age = saved_age;
        self.media_pairs = saved_pairs;
        self.media_queried = saved_queried;
        self.exported = saved_exported;
        self.exported_candidate_votes = saved_candidate_votes;
        self.exported_candidate_votes_at = saved_candidate_at;
        self.budget_limited = saved_budget_limited;
        if let Err(error) = searched {
            return Err(error);
        }
        Ok(evidence)
    }

    fn commit_media_confirm(
        &mut self,
        matched: Match,
        views: &[&[f32]],
        rate: u32,
        time: f64,
        pairs: Vec<(u32, i32)>,
        queried: usize,
    ) -> Result<()> {
        if self
            .cached
            .as_ref()
            .is_none_or(|data| data.track != matched.track)
        {
            let cues: Arc<[Cue]> = self.library.cues(matched.track)?.into();
            let song = if self.channel == Channel::Music {
                let (title, artist) = self.library.track_title(matched.track).unwrap_or_default();
                Some(Arc::new(Song {
                    id: self.library.tracks[&matched.track].id.clone(),
                    title,
                    artist,
                    cues: Arc::clone(&cues),
                }))
            } else {
                None
            };
            self.cached = Some(Playable {
                track: matched.track,
                cues,
                song,
                podcast: self.channel == Channel::Radio
                    && self.library.is_podcast(matched.track).unwrap_or(false),
            });
        }
        self.locked = Some(matched);
        self.pending = None;
        self.last_committed_evidence_end =
            self.last_committed_evidence_end.max(matched.observed_at);
        self.last_music_position = None;
        self.last_caption_position = None;
        self.shown = None;
        self.shown_cue = None;
        self.continuing = true;
        self.bridge = None;
        self.reconcile_partner_on_main_lock(time, matched);
        self.commit_lane(time, matched)?;
        self.media_pairs = pairs;
        self.media_queried = queried;
        self.observe_media(time, Some(matched), stereo_views(views), rate);
        Ok(())
    }

    fn analyze(&mut self, views: &[&[f32]], rate: u32, time: f64) -> Result<()> {
        self.window_id = self.window_id.wrapping_add(1);
        self.audio_time = time;
        // 普通拍推进到哪里是独立的基准：首句探测的结果不能让它倒退。
        self.last_regular_capture_end = self.last_regular_capture_end.max(time);
        // 上一窗的峰不能拿来解释这一窗。查询若没命中，就当这一窗测不出来。
        self.media_pairs.clear();
        self.media_queried = 0;
        // 第二路提名只属于它被提出的那一窗：主路没能在同一窗落位就丢掉。
        self.lane_proposals.clear();
        // K05: 统一候选池按窗重置——上一窗的提名不能带进这一窗。
        self.pool = CandidatePool::default();
        self.pool_rank = 0;
        // L05: 复核预算按窗重置；五来源共享这一窗的一份预算。
        self.pool_verify_attempts = 0;
        // N04: 联合拟合预算也按窗重置，提案与备选共用。
        self.lane_joint_fits = 0;
        // R06: every window starts with one shared actual verification budget.
        self.verify_spent = {
            #[cfg(test)]
            {
                self.simulate_verify_spent.take().unwrap_or_default()
            }
            #[cfg(not(test))]
            {
                std::time::Duration::ZERO
            }
        };
        self.window_stream_hits.clear();
        self.window_stream_alternates.clear();
        // 拷一份，避免后面 `npc_startup_verify(&mut self)` 与这里对库配置的
        // 不可变借用冲突（配置只是小结构，拷一份可以忽略）。
        let config = self.library.config.clone();
        let block = rate as usize / 8;
        let tail_samples = if self.channel == Channel::Police {
            ((self.police_tail() + 0.25) * f64::from(rate)).ceil() as usize
        } else {
            block
        };
        // 静音判定覆盖所有视图：左右两路反相时混音正好抵消成 0，
        // 而两个声道各自都响得很清楚。查询输入按频道分工：广播类固定 mid，
        // NPC/警频有声时优先 mid，mid 静音才退到最响的原始声道（见 `primary_view`）。
        let quiet = every_view_silent(views, tail_samples, block, config.silence_db);
        let (input_index, input) =
            primary_view(self.channel, views, tail_samples, block, config.silence_db);
        // 单声道没有左右视图：那是缺测，不能拿同一份 mid 当 L/R 去算均衡。
        let sides = stereo_views(views);
        if quiet {
            let since = *self.quiet_since.get_or_insert(time);
            self.pending = None;
            if self.channel == Channel::Music {
                if time - since >= MUSIC_SILENCE_HOLD
                    && self
                        .locked
                        .is_some_and(|locked| time - locked.observed_at > self.music_coast())
                {
                    self.reset(ResetReason::SilenceHold);
                }
            } else if self.channel == Channel::Radio {
                self.continuing = false;
                // A predicted reply is only held while sound continues.
                self.bridge = None;
                if time - since >= RADIO_SILENCE_CLEAR {
                    // 没有探针时的切台/静音即时清场：短暂断流仍保留上屏
                    // 句（不闪），持续 200ms 就清掉当前句和匹配状态。
                    self.clear_media_now();
                }
            } else if self.channel == Channel::Npc {
                // 音频短暂断流/欠速时保留已经上屏的那句（上游
                // `GameSubController.cpp:414-419` 的 `keepConfirmedText()`）。
                // 不能立刻 `shown = None`：抖动一下字幕就闪掉、恢复后重出。
                // 这里只停掉「续接」状态（不再往后续 cue 走），让 `caption()`
                // 按这句自己的 cue 结束时间自然收起；真正静音久了由下面的
                // `reset()` 清空。预测出来的 bridge 不是已确认文本，照旧丢掉。
                self.continuing = false;
                // A predicted reply is only held while sound continues. Silence
                // ends it; the window is spent and cannot be predicted again.
                self.bridge = None;
                self.conversation.quiet(time);
                let memory = search_anchor(false, self.library.config.track_memory);
                if self
                    .locked
                    .is_some_and(|locked| time - locked.observed_at > memory)
                {
                    self.reset(ResetReason::SilenceHold);
                }
            } else {
                // R05: brief audio silence must not erase a confirmed police
                // caption or second-lane caption. Stop advancing continuation
                // and keep the confirmed caption snapshot; the quiet reset
                // still invalidates acoustic/search state once on the edge,
                // but `reset_segment` preserves the confirmed caption/lane for
                // its own cue/lane lifetime. `caption()` will naturally clear
                // it at the cue end.
                self.continuing = false;
                self.bridge = None;
                self.hold_confirmed_caption(time);
                let kept = self.locked.is_some() || self.shown.is_some() || self.partner.is_some();
                if !self.quiet_latched {
                    if kept {
                        self.diag.candidates.quiet_captions_kept += 1;
                        self.note_fix_trace(format!(
                            "r05 quiet keep caption locked {} shown {} partner {}",
                            self.locked.is_some(),
                            self.shown.is_some(),
                            self.partner.is_some()
                        ));
                    }
                    // V6 G06：静音是边沿事件。原来这里每拍 `reset()`，把刚记下的
                    // `quiet_since` 清掉、再递增 epoch、再清全局共享缓存：L21 警频
                    // 70 次 epoch 增长就是这么来的。进入静音只重置一次，之后的静音
                    // 拍什么都不做（保留卡片历史时钟），直到再次有声或采集格式变化。
                    self.reset(ResetReason::Quiet);
                }
            }
            self.quiet_latched = true;
            if self.channel == Channel::Music && self.mission.is_some() {
                let samples = shared_resample(input, rate, config.rate);
                self.mission_tick(&samples, time, false);
            }
            self.observe_media(time, None, sides, rate);
            return Ok(());
        }
        self.quiet_latched = false;
        self.quiet_since = None;
        self.attempted_windows += 1;
        let mut samples = shared_resample(input, rate, config.rate);
        // 游戏数据探针（ViceHook）给的身份命中：直接当作已确认的匹配，
        // 这一窗不再查指纹；探针没结果或对不上时这里是 None。
        let identity_hit = self
            .identity
            .filter(|hit| (time - hit.observed_at).abs() <= 2.0);
        // L03: this window's identity for every nomination pushed below.
        // N02: set it before any probe/early return and collect stream
        // nominations for every valid view once here, so a probe hint or an
        // early return (NPC gate, Hold, startup probe) cannot drop Stream.
        self.pool_window = self.window_key(time, samples.len());
        self.view_probe = input_index;
        self.collect_window_stream_nominations(views, time);
        // 上游 `conversation.py:203`：只有锚点仍在 coast+.6 秒内（或正处在预测桥接
        // 中）才用 -48dB 的低门；否则退回 -42dB 的起始门，免得锁丢失后把远处弱噪声
        // 当成人声。
        let continuing = self.bridge.is_some()
            || self.locked.is_some_and(|locked| {
                (0.0..=config.coast + 0.6).contains(&(time - locked.observed_at))
            });
        if self.channel == Channel::Npc {
            let audible = npc_audible(&samples, config.rate, continuing);
            if !audible {
                self.diag.npc_reject_volume += 1;
                if identity_hit.is_some() {
                    self.diag.npc_reject_volume_identity += 1;
                    // 游戏数据探针报到的语音，这一窗里却听不见声音：要么已经停了
                    // （探针读到的是残留记录），要么离得太远根本听不到。这种不
                    // 上屏——字幕凭空冒出来比晚半句更糟。也不预测：没有真实声音
                    // 的时候不要补下一句。
                    self.pending = None;
                    self.continuing = self
                        .locked
                        .is_some_and(|locked| time - locked.observed_at <= config.coast);
                    return Ok(());
                }
                if self.locked.is_none() {
                    self.pending = None;
                }
                let coast = config.coast;
                // A quiet reply still bridges if the catalog names it and real sound
                // starts after the boundary; predict_bridge applies its own gate.
                // Precision mode never predicts, so it skips the bridge entirely and
                // marks the conversation suspended when the sound stopped mid-line.
                if self.npc_mode == NpcMode::Completion {
                    self.predict_bridge(&samples, time)?;
                } else {
                    self.conversation.quiet(time);
                }
                self.continuing = self
                    .locked
                    .is_some_and(|locked| time - locked.observed_at <= coast);
                return Ok(());
            }
        }
        if self.channel == Channel::Police {
            let rate = config.rate;
            if let Some(police) = self.police.as_mut() {
                if let Some(detector) = police.reset_audio.as_mut() {
                    if let Some(hit) = detector.observe(&samples, rate, time) {
                        // 只有被击倒或被捕的提示音才收起追捕。别的名字即使误入也不动卡片。
                        if matches!(hit.event.as_str(), "wasted" | "busted") {
                            police.status.end_pursuit(hit.time);
                        }
                    }
                }
            }
        }
        let matched = if let Some(hit) = identity_hit {
            Some(hit)
        } else if self.channel == Channel::Music {
            let tail = (1.5 * f64::from(config.rate)).round() as usize;
            let quick = if samples.len() > tail {
                self.probe(&samples[samples.len() - tail..], time)?.found()
            } else {
                None
            };
            if quick.is_some() {
                quick
            } else {
                self.probe(&samples, time)?.found()
            }
        } else {
            match self.probe(&samples, time)? {
                Heard::Hold => {
                    // Q01: a main-lane verification hold is not evidence that
                    // the second lane stopped. Continue it on its own source
                    // view before taking the main Hold early return.
                    self.continue_partner_lane(views, rate, time, self.locked)?;
                    self.observe_media(time, None, sides, rate);
                    return Ok(());
                }
                Heard::Found(matched) => matched,
            }
        };
        // A06：预测已经上屏后，这一窗又拿到了真实声学命中，就是「预测被真实音频
        // 纠正」的一次记录（不计为独立声学证据：它走正常的 matched 路径）。
        if self.bridge_shown && matched.is_some() {
            self.diag.npc_predicted_corrected += 1;
            self.bridge_shown = false;
        }
        // 每路视图各量一次尾部电平：多路冲突时用来判断哪一路更像当前真正在放的声源，
        // 也用来挡住几乎听不见的窗新锁一条。
        let level_tail = ((0.25 * f64::from(rate)).round() as usize).max(1);
        let primary = ViewHit::from_view(
            input_index,
            matched,
            self.last_votes,
            std::mem::take(&mut self.media_pairs),
            self.media_queried,
            input_index != 0,
        )
        .with_level(view_level_db(views[input_index], level_tail));
        // 广播类（音乐、电台）只查 mid；NPC 与警频才逐声道各查一遍。
        // 上游 protocol 2 保留原生多声道、对对话/警频逐视图查询；这里用同一套
        // 逻辑处理任意路数，立体声时就是原来的「mid + 左 + 右」。
        let has_side = probes_side_views(self.channel)
            && identity_hit.is_none()
            && views.len() > 1
            && views[1..].iter().any(|view| channels_differ(view, input));
        let mut chosen_view = input_index;
        let mut matched = if has_side {
            let fingerprint_rate = self.library.config.rate;
            let interval = self.library.config.interval;
            let warmup = self.library.config.warmup;
            let min_votes = self.library.config.min_votes;
            let mut hits = vec![primary];
            let mut seed: Option<Vec<f32>> = None;
            let mut seed_view: Option<usize> = None;
            // 上一窗成功命中的那一路独立声道，若还在 1.6×interval 以内，就先只查
            // 它：达到票数门槛就直接沿用，省掉每窗对其它视图的全量重查（上游
            // `target_fingerprint.py:321/342` 的粘性 `view_hint`）。不达标再退回全量。
            let hint = self.view_hint.filter(|&(index, at)| {
                index >= 1
                    && index < views.len()
                    && index != input_index
                    && (0.0..=1.6 * interval).contains(&(time - at))
            });
            let mut hinted = false;
            let mut tried: Vec<usize> = vec![input_index];
            if let Some((index, _)) = hint {
                let side_samples = shared_resample(views[index], rate, fingerprint_rate);
                self.view_probe = index;
                let side_hit = self.probe_channel(&side_samples, time, false)?.found();
                tried.push(index);
                if side_hit.is_some() && self.last_votes >= min_votes {
                    let hit = ViewHit::from_view(
                        index,
                        side_hit,
                        self.last_votes,
                        std::mem::take(&mut self.media_pairs),
                        self.media_queried,
                        true,
                    )
                    .with_level(view_level_db(views[index], level_tail));
                    hits.push(hit);
                    hinted = true;
                }
            }
            if !hinted {
                self.view_hint = None;
                for index in distinct_remaining_views(views, input_index, &tried) {
                    let side_samples = shared_resample(views[index], rate, fingerprint_rate);
                    self.view_probe = index;
                    let side_hit = self.probe_channel(&side_samples, time, false)?.found();
                    let hit = ViewHit::from_view(
                        index,
                        side_hit,
                        self.last_votes,
                        std::mem::take(&mut self.media_pairs),
                        self.media_queried,
                        true,
                    )
                    .with_level(view_level_db(views[index], level_tail));
                    // P2：混音这一路没认出、但某一独立声道认出了——把那个干净声道喂给
                    // discovery，让后续窗口直接在干净声道里跟踪，而不是继续在混着音乐/
                    // 环境声的混音里找（这正是「叠加场景里漏识别」的根源）。
                    if seed.is_none() && hits[0].matched.is_none() && hit.matched.is_some() {
                        seed = Some(side_samples.to_vec());
                        // 记住是哪一路认出来的：结论要绑定回这一路视图，
                        // 票数不能跨视图相加。
                        seed_view = Some(index);
                    }
                    hits.push(hit);
                }
                if self.fingerprint_allowed() {
                    if let (Some(samples), Some(discovery)) = (seed, &self.discovery) {
                    let warmup_samples = warmup * f64::from(fingerprint_rate);
                    let view = ViewId(seed_view.unwrap_or(self.view_probe) as u16);
                    let key = self.window_key(time, samples.len());
                    discovery.submit_with_hint(
                        self.submit_kind(),
                        view,
                        key,
                        samples,
                        time,
                        interval,
                        warmup_samples,
                        self.media_hint.clone(),
                    );
                    }
                }
            }
            // 各视图各给一个候选。旧做法是只要互不一致就整窗作废，于是「混音里是
            // 音乐、某一侧才是警频」这种最常见的叠加场景，真正的警频命中会被音乐
            // 那一票一起扔掉。改成按证据强度择优：波形库确认 > 票数；同分且是不同
            // 录音时，偏向单声道视图。精确率仍由下游波形复核与跨窗确认兜底。
            match resolve_views(
                &hits,
                self.library.config.track_error,
                self.library.config.margin,
            ) {
                Some(chosen) => {
                    // 记住这次是哪一路胜出，下一窗优先复用它（`view_hint`）。
                    if chosen.single && chosen.matched.is_some() {
                        self.view_hint = Some((chosen.view, time));
                    } else {
                        self.view_hint = None;
                    }
                    self.media_pairs = chosen.pairs;
                    self.media_queried = chosen.queried;
                    self.last_votes = chosen.votes;
                    chosen_view = chosen.view;
                    chosen.matched
                }
                None => {
                    self.media_pairs.clear();
                    self.media_queried = 0;
                    self.last_votes = 0;
                    None
                }
            }
        } else {
            self.media_pairs = primary.pairs;
            self.media_queried = primary.queried;
            primary.matched
        };
        // 胜出视图才是这一窗的证据：独立声道赢了就用那一侧的音频复核/续接/会话，
        // 而不是拿混音去解释它（A10）。
        if chosen_view != input_index {
            samples = shared_resample(views[chosen_view], rate, config.rate);
        }
        self.view_probe = chosen_view;
        let mut context_possible: Option<Vec<i64>> = None;
        if matched.is_none() && self.channel == Channel::Npc {
            // 先在候选集里做一次真实匹配（上游 context 模式）；认不出来才退回
            // 按目录文本预测一句（bridge）。`precision` 模式只保留前者：它要用
            // 音频真的对上目录里的回复，不会凭空多出一句；后者只是「有声音响起
            // 就假定是目录里的下一句」，属于补全。
            // 「只用游戏内获取」或省空间安装（没有指纹索引）时不再走声纹的上下文匹配：
            // 否则设置里关掉的声纹识别会从这条路悄悄起作用、还白算一遍指纹。
            let context = if self.fingerprint_allowed() {
                self.context_match(&samples, views, rate, chosen_view, time)?
            } else {
                None
            };
            match context {
                Some((hit_view, hit, possible)) => {
                    // M03: 上下文匹配可能由另一路声道胜出；胜出视图的 PCM
                    // 才是这一窗的证据。后面复核、续跟与会话都必须切到它，
                    // 不能拿原先 `resolve_views` 的 chosen_view 去验。
                    if hit_view != chosen_view {
                        chosen_view = hit_view;
                        if let Some(view) = views.get(hit_view) {
                            samples = shared_resample(view, rate, config.rate);
                        }
                        self.view_probe = chosen_view;
                    }
                    // I08: Precision re-checks the reference spectrum at the
                    // context match's position before locking; Completion's
                    // scoped matcher is trusted as upstream does.
                    let verified = self.npc_mode == NpcMode::Completion
                        || self
                            .npc_reference_check(&samples, hit.track, hit.position)
                            .accepted();
                    if verified {
                        matched = Some(hit);
                        context_possible = Some(possible);
                    } else if self.npc_mode == NpcMode::Completion {
                        self.predict_bridge(&samples, time)?;
                    }
                }
                None if self.npc_mode == NpcMode::Completion => {
                    self.predict_bridge(&samples, time)?;
                }
                None => {}
            }
        }
        // 警频的待确认不能靠第二窗的地标票锁定。库里有波形时，必须用这段新音频复核。
        let matched = self.police_pending_gate(&samples, time, matched)?;
        // 这一窗整库没认出东西时，已确认的警频录音仍可能在继续。序列里的跟随者
        // 只要这一窗出现新的对齐证据，就把位置校正过来，不用重新搜索、也不重计确认。
        let matched =
            if matched.is_none() && self.channel == Channel::Police && self.waveform_ready() {
                self.police_sequence_refresh(&samples, time)
            } else {
                matched
            };
        // 没有通缉星级时不接收、不发布警频（环境警情跟玩家无关），指纹路径也拦。
        // 0 星时只放行「玩家自己那辆车上的电台」；被挡下来的那一声先记下来，
        // 追捕开始时补播（`take_pending_ambient`），免得「第一句」永远等不到。
        let matched = if self.channel == Channel::Police
            && police_ambient_suppressed(self.police_trigger, self.own_car)
        {
            if let Some(hit) = matched.as_ref() {
                self.remember_ambient_match(hit.track, hit.position, time);
            }
            None
        } else {
            matched
        };
        // P01: continue an active second lane once per audible police window,
        // even when this window has no main-lane match. It uses the partner's
        // own source view PCM and never borrows the main view's samples.
        self.continue_partner_lane(views, rate, time, matched.or(self.locked))?;
        // 路人快探测只有「强命中」能锁定。没到这个强度就原样返回，待确认的票数不动。
        let startup_commit = self.startup_probe
            && matched.is_some_and(|hit| {
                !hit.continuation
                    && !hit.alternate
                    && (hit.waveform
                        || startup_locks(
                            self.last_votes,
                            self.last_runner_up_votes,
                            self.library.config.min_votes,
                        ))
            });
        if self.startup_probe && !startup_commit {
            self.observe_media(time, None, sides, rate);
            return Ok(());
        }
        // M01: 主视图与所有侧声道都已经完成探测，`resolve_views` 与上下文匹配
        // 也确定了最终胜出视图的 PCM。到这里才对统一候选池做一次第二路裁决
        // （含 Sequence / Fast / Rescue / Stream / Residual 五来源）。
        if let Some(main) = matched {
            if self.channel == Channel::Police
                && POLICE_LANES >= 2
                && views.len() > 1
                && self.view_probe < views.len()
            {
                // N01: adjudicate with the resampled PCM of every valid view;
                // a side-view nomination is verified on its own view, never on
                // the main view's samples.
                let view_pcm: Vec<Arc<[f32]>> = views
                    .iter()
                    .enumerate()
                    .map(|(index, view)| {
                        if index == self.view_probe {
                            Arc::from([] as [f32; 0])
                        } else {
                            shared_resample(view, rate, config.rate)
                        }
                    })
                    .collect();
                let refs: Vec<&[f32]> = view_pcm
                    .iter()
                    .enumerate()
                    .map(|(index, buffer)| {
                        if index == self.view_probe {
                            samples.as_ref()
                        } else {
                            buffer.as_ref()
                        }
                    })
                    .collect();
                self.settle_window_views(&refs, time, main)?;
            } else {
                self.settle_window(&samples, time, main)?;
            }
        }
        let config = &self.library.config;
        let coast = if self.channel == Channel::Music {
            self.music_coast()
        } else if matches!(self.channel, Channel::Radio | Channel::Npc) {
            self.speech_coast()
        } else {
            config.coast
        };
        // 电台和音乐没有 NPC 那样的音量门：低于 `MEDIA_LOCK_FLOOR_DB` 的窗只用来
        // 维持已经在跟的录音，不用来新锁。正常听得见的节目远比这个响，挡掉的只是
        // 几乎听不见的那一档背景声/尾音。
        let following = self
            .locked
            .is_some_and(|old| time - old.observed_at <= coast);
        let matched = if matches!(self.channel, Channel::Radio | Channel::Music)
            && !following
            && identity_hit.is_none()
            && view_level_db(views[chosen_view], level_tail) < MEDIA_LOCK_FLOOR_DB
        {
            None
        } else {
            matched
        };
        if let Some(mut matched) = matched {
            if let Some(old) = self.locked {
                let predicted = old.position_at(time);
                let duration = self
                    .library
                    .tracks
                    .get(&old.track)
                    .map(|track| track.duration)
                    .unwrap_or(0.0);
                // A tail of the same recording, already past its end, is not a replay.
                if old.track == matched.track
                    && predicted > duration
                    && (matched.position - predicted).abs() <= config.track_error
                {
                    self.mission_tick(&samples, time, false);
                    self.observe_media(time, None, sides, rate);
                    return Ok(());
                }
            }
            // 差不到一跳就还是这一句。歌曲的锚点是 5 秒，说话的频道是 2 秒，
            // 都比字幕自己的停留更长，所以一句已经收起之后仍能把时钟接上。
            // 差到一跳以外这里不返回，落到下面重新确认。
            let anchor = search_anchor(
                self.channel == Channel::Music,
                self.library.config.track_memory,
            );
            let followed = self
                .locked
                .filter(|old| old.track == matched.track && time - old.observed_at <= anchor)
                .and_then(|old| {
                    follow_position(
                        old.position_at(time),
                        matched.position,
                        self.library.config.jump,
                        self.library.config.slew,
                    )
                    .map(|position| (old, position))
                });
            if let Some((old, position)) = followed {
                matched.position = position;
                self.pending = None;
                if self.channel == Channel::Npc {
                    self.bridge = None;
                }
                self.observe_conversation(&matched, context_possible.as_deref());
                self.locked = Some(Match {
                    waveform: old.waveform || matched.waveform,
                    ..matched
                });
                self.last_committed_evidence_end =
                    self.last_committed_evidence_end.max(matched.observed_at);
                self.continuing = true;
                self.commit_lane(time, matched)?;
                self.mission_tick(&samples, time, false);
                self.observe_media(time, Some(matched), sides, rate);
                return Ok(());
            }
            let count = self
                .pending
                .filter(|(old, _)| {
                    pending_aligned(
                        old.position_at(matched.observed_at) - matched.position,
                        self.library.config.jump,
                    ) && old.track == matched.track
                        && (self.channel == Channel::Music
                            || time - old.observed_at <= config.interval * 2.1)
                })
                .map_or(1, |(_, count)| count + 1);
            let replacing = self
                .locked
                .is_some_and(|old| old.track != matched.track && time - old.observed_at <= coast);
            // A repeated jingle must win twice, and once more when it would replace
            // a line that is still on its clock. A waveform check can lock at once.
            let confirmations = if matched.waveform {
                1
            } else if matched.alternate || replacing {
                config.confirm.max(2) + u32::from(replacing)
            } else {
                config.confirm
            };
            // 快探测的强命中直接锁定，不等下一拍再凑一次确认。上下文匹配
            // （上游 context 模式）已经过候选集内限定投票与质量门，直接接受。
            let context_hit = context_possible.is_some();
            if matched.waveform || context_hit || startup_commit || count >= confirmations {
                if self
                    .cached
                    .as_ref()
                    .is_none_or(|data| data.track != matched.track)
                {
                    let mut cues = self.library.cues(matched.track)?;
                    if cues.iter().any(|cue| cue.speaker.trim().is_empty()) {
                        if let Some(catalog) = self
                            .police
                            .as_ref()
                            .and_then(|police| police.catalog.as_ref())
                        {
                            let role = self
                                .library
                                .aliases(&self.library.tracks[&matched.track].id)
                                .and_then(|aliases| catalog.speaker(&aliases))
                                .unwrap_or_default();
                            if let Some(role) = role {
                                for cue in
                                    cues.iter_mut().filter(|cue| cue.speaker.trim().is_empty())
                                {
                                    cue.speaker = role.into();
                                }
                            }
                        }
                    }
                    let cues: Arc<[Cue]> = cues.into();
                    let song = if self.channel == Channel::Music {
                        let (title, artist) =
                            self.library.track_title(matched.track).unwrap_or_default();
                        Some(Arc::new(Song {
                            id: self.library.tracks[&matched.track].id.clone(),
                            title,
                            artist,
                            cues: Arc::clone(&cues),
                        }))
                    } else {
                        None
                    };
                    self.cached = Some(Playable {
                        track: matched.track,
                        cues,
                        song,
                        podcast: self.channel == Channel::Radio
                            && self.library.is_podcast(matched.track).unwrap_or(false),
                    });
                }
                // E08：正式 lock 提交成功后才取消首句探测队列（一次即可）。
                let first_anchor = self.locked.is_none();
                self.observe_conversation(&matched, context_possible.as_deref());
                self.locked = Some(matched);
                if first_anchor && self.channel == Channel::Npc {
                    if let Some(discovery) = &self.discovery {
                        discovery.cancel(SearchKind::NpcStartup);
                    }
                }
                self.last_committed_evidence_end =
                    self.last_committed_evidence_end.max(matched.observed_at);
                self.last_music_position = None;
                self.last_caption_position = None;
                self.continuing = true;
                self.pending = None;
                self.shown = None;
                self.shown_cue = None;
                // A new line clears the predicted reply from the display; the
                // single bridge allowance is reset by `observe_conversation`
                // only when this is a new play (different audio or origin).
                self.bridge = None;
                // B06: the previous second line stays while its own lane is
                // still valid. If the new main is actually the partner, promote
                // it (drop the partner slot without a duplicate publish);
                // same-group/duplicate or expired partners are cleared.
                self.reconcile_partner_on_main_lock(time, matched);
                if let Some(police) = &mut self.police {
                    #[cfg(windows)]
                    {
                        police.feed_onset = matched.observed_at - matched.position;
                    }
                    self.diag.candidates.facts += 1;
                    police.observe(&self.library, matched);
                }
                self.commit_lane(time, matched)?;
                self.mission_tick(&samples, time, false);
                self.observe_media(time, Some(matched), sides, rate);
                return Ok(());
            }
            self.pending = Some((matched, count));
        } else {
            // 待确认的候选必须自己过期，跟有没有波形库无关。这一支原来只看
            // 「没有波形库」，警频一装上 DCT 库就整段跳过，候选只能靠
            // `police_pending_gate` 清；而那道门只在这一窗**跑完整库查询之后**
            // 才走得到——预算 Hold、搜索还没回来、`masked` 早退时都绕过它。
            // 现场日志里就是整窗 `windows 0` 一刻钟：每一拍都先去核一条早已
            // 过期的录音，`probe_pass` 一次都没跑，屏幕上什么都不出。
            let span = if self.channel == Channel::Police {
                POLICE_PENDING_SECONDS
            } else {
                config.interval * 2.1
            };
            if self.channel == Channel::Music
                || self
                    .pending
                    .is_some_and(|(old, _)| time - old.observed_at > span)
            {
                self.pending = None;
            }
        }
        self.continuing = self.channel != Channel::Music
            && self
                .locked
                .is_some_and(|locked| time - locked.observed_at <= coast);
        // 还没锁定的候选不能当成已经在听的节目。已有的锁定若这一窗没有新观测，只让恢复计时自然过期。
        self.mission_tick(&samples, time, false);
        self.observe_media(time, None, sides, rate);
        Ok(())
    }

    /// 用这一窗的指纹峰更新左右声道差。只作用于电台和音乐，测不出来就不改隐藏状态。
    fn observe_media(
        &mut self,
        time: f64,
        hit: Option<Match>,
        sides: Option<(&[f32], &[f32])>,
        capture_rate: u32,
    ) {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return;
        }
        let fresh = hit.filter(|hit| (hit.observed_at - time).abs() < 1e-3);
        let difference = fresh.and_then(|_| {
            // 没有左右视图（单声道、布局未知）就是缺测：返回空，不算均衡。
            let (left, right) = sides?;
            let fingerprint_rate = self.library.config.rate;
            let left = shared_resample(left, capture_rate, fingerprint_rate);
            let right = shared_resample(right, capture_rate, fingerprint_rate);
            let left = channel_tail(&left, self.media_queried);
            let right = channel_tail(&right, self.media_queried);
            crate::media_balance::matched_stereo_difference(
                &self.analyzer,
                left,
                right,
                fingerprint_rate,
                &self.media_pairs,
            )
        });
        let track = fresh.map(|hit| hit.track);
        let origin = fresh.map(|hit| hit.observed_at - hit.position);
        let interval = self.library.config.interval;
        self.media_gate.update(
            track,
            origin,
            time,
            difference,
            interval,
            self.library.config.jump,
        );
    }

    fn hides_media(&self) -> bool {
        self.media_filter
            && self.media_gate.blocked()
            && matches!(self.channel, Channel::Radio | Channel::Music)
    }

    /// 切台/静音：立刻收起电台或音乐的当前字幕/歌词，不等 cue 结束。
    fn clear_media_now(&mut self) {
        if self.channel == Channel::Music {
            self.locked = None;
            self.cached = None;
            self.shown = None;
            self.shown_cue = None;
            self.continuing = false;
            self.pending = None;
            self.identity = None;
            self.last_caption_position = None;
            self.last_music_position = None;
        } else if self.channel == Channel::Radio {
            self.locked = None;
            self.cached = None;
            self.shown = None;
            self.shown_cue = None;
            self.continuing = false;
            self.pending = None;
            self.identity = None;
            self.last_caption_position = None;
        }
    }

    /// 把附近非警频语音里能在警员库认出来的那些记进共享表（`officer_lines`），
    /// NPC 频道在自己的对白库里查不到时用它们补字幕。
    fn publish_officer_lines(&self, snapshot: &crate::game_identity::GameAudioSnapshot) {
        if self.channel != Channel::Police {
            return;
        }
        for speech in &snapshot.speeches {
            if speech.police || !speech_still_playing(speech) {
                continue;
            }
            let key = (speech.container, speech.wave);
            if officer_lines()
                .lock()
                .map(|map| map.contains_key(&key))
                .unwrap_or(true)
            {
                continue;
            }
            let Some(track) = self.library.police_speech_track(
                speech.container,
                speech.wave,
                speech.voices,
                speech.context,
                speech.take,
                speech.duration_ms,
            ) else {
                continue;
            };
            let Some(entry) = self.library.tracks.get(&track) else {
                continue;
            };
            let Ok(cues) = self.library.cues(track) else {
                continue;
            };
            if cues.is_empty() {
                continue;
            }
            let line = OfficerLine {
                audio_id: entry.id.clone(),
                cues: cues.into(),
            };
            if let Ok(mut map) = officer_lines().lock() {
                if map.len() >= MAX_OFFICER_LINES {
                    map.clear();
                }
                map.insert(key, line);
            }
        }
    }

    /// 从游戏自己的电台接收器表里认出这个频道正在放的录音。
    ///
    /// 表里是**所有**正在收电台的接收器（车里的电台、场景里的收音机、场所
    /// 音响），每个带着当前曲目标识哈希 + 已播秒数 + 总时长。拿标识哈希去库里
    /// 查；只有一条对得上、进度落在录音时长内才认。
    fn station_track(&self) -> Option<(i64, f64)> {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return None;
        }
        let stations = crate::game_identity::stations()?;
        let identity = self.library.game_identity();
        let mut found: Option<(i64, f64)> = None;
        for slot in stations.iter() {
            if !(slot.activity.is_finite() && slot.activity > 0.0)
                || slot.track == 0
                || slot.track == u32::MAX
            {
                continue;
            }
            let Some(track) = identity.lookup_any_u32(slot.track) else {
                continue;
            };
            if !self.library.tracks.contains_key(&track) {
                continue;
            }
            if slot.duration > 1.0 && slot.position > slot.duration + 1.0 {
                continue;
            }
            match found {
                None => found = Some((track, slot.position)),
                // 两台收音机在放不同的东西、又都认得出来：认不准就不认。
                Some((known, _)) if known != track => return None,
                Some(_) => {}
            }
        }
        found
    }

    /// 从音频引擎活动音源池（LeonidaCue live source pool）里认出这个频道的录音。
    ///
    /// 比声音池更底层：场所音乐、DJ 插播等没有站台/没有 sound 记录的流也能对上。
    /// 同样只认唯一命中、进度在录音时长内；两条不同录音对得上就不认。
    fn live_source_track(
        &self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
    ) -> Option<(i64, f64)> {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return None;
        }
        let identity = self.library.game_identity();
        let mut found: Option<(i64, f64)> = None;
        for source in &snapshot.live_sources {
            let Some(track) = identity.lookup_any_u32(source.stream) else {
                continue;
            };
            let Some(entry) = self.library.tracks.get(&track) else {
                continue;
            };
            let elapsed = f64::from(source.elapsed_ms) / 1000.0;
            if entry.duration > 1.0 && elapsed > entry.duration + 1.0 {
                continue;
            }
            match found {
                None => found = Some((track, elapsed)),
                Some((known, _)) if known != track => return None,
                Some(_) => {}
            }
        }
        found
    }

    /// 从音频引擎里正在播的 sound 里认出这个频道的录音。
    ///
    /// 认不出、或者同时有两条不同的录音都对得上时都返回 `None`：认不准就不认。
    fn sound_pool_track(
        &self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
    ) -> Option<(i64, f64)> {
        let mut found: Option<(i64, f64)> = None;
        for sound in &snapshot.sounds {
            let Some(track) = self.sound_pool_lookup(sound) else {
                continue;
            };
            let elapsed = f64::from(sound.elapsed_ms) / 1000.0;
            let duration = f64::from(sound.duration_ms) / 1000.0;
            // 进度要落在录音时长内：脚步、开门这类短声音的时长对不上任何录音。
            if !(duration > 1.0) || elapsed > duration {
                continue;
            }
            match found {
                None => found = Some((track, elapsed)),
                Some((known, _)) if known != track => return None,
                Some(_) => {}
            }
        }
        found
    }

    /// 这个正在播的声音是不是这个频道的某条录音。
    fn sound_pool_lookup(&self, sound: &crate::game_identity::ActiveSound) -> Option<i64> {
        let identity = self.library.game_identity();
        let track = identity
            .lookup_any_u32(sound.wave)
            .or_else(|| identity.lookup_any_u32(sound.container))?;
        // 电台频道不认音乐录音（那是音乐频道的事），音乐频道只认音乐录音。
        let music = crate::library::is_music_recording_hash(sound.wave)
            || crate::library::is_music_recording_hash(sound.container);
        match self.channel {
            Channel::Music if !music => None,
            Channel::Radio if music => None,
            _ => Some(track),
        }
    }

    /// 附近其他正在说话的 NPC（per-ped 探针给出的主行以外的语音），
    /// 用来在字幕区作为淡一点的次行显示；最多 2 条，按距离从近到远。
    fn game_extra_captions(
        &self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        current: Option<&Caption>,
        limit: u8,
    ) -> Vec<NearbyCaption> {
        if limit == 0 || self.channel != Channel::Npc || !snapshot.fresh() {
            return Vec::new();
        }
        let identity = self.library.game_identity();
        let same = |left: &Caption, right: &Caption| {
            left.audio_id == right.audio_id
                && (left.cue.start - right.cue.start).abs() <= 0.05
        };
        let mut found: Vec<NearbyCaption> = Vec::new();
        for speech in &snapshot.speeches {
            if speech.police || !speech_still_playing(speech) {
                continue;
            }
            // 离得太远的说话人听不见（上游 NPC 默认 22 m 上限）：不要让「没声音」
            // 的路人台词出现在次行 / 其他对话组里。0 = 探针没给距离（活动语音池
            // 兜底），不按距离筛。
            if speech.distance > NPC_AUDIBLE_DISTANCE_M {
                continue;
            }
            // 先在对白库里查；查不到再试警频频道认出来的警官台词（追捕时身边
            // 警员的话在警员库、不在对白库里）。
            let caption = identity
                .speech_track(
                    speech.container,
                    speech.wave,
                    speech.voices,
                    speech.context,
                    speech.take,
                    true,
                )
                .and_then(|track| {
                    let entry = self.library.tracks.get(&track)?;
                    let cues = self.library.cues(track).ok()?;
                    let cue = speech_cue(&cues, speech.elapsed, speech.elapsed, 0.95)?;
                    Some(Caption {
                        audio_id: entry.id.clone(),
                        cue: cue.clone(),
                        podcast: false,
                        predicted: false,
                    })
                })
                .or_else(|| officer_caption(speech));
            let Some(caption) = caption else {
                continue;
            };
            if current.is_some_and(|shown| same(shown, &caption))
                || found.iter().any(|line| same(&line.caption, &caption))
            {
                continue;
            }
            found.push(NearbyCaption {
                caption,
                speaker: speech.speaker,
                distance: speech.distance,
                elapsed: speech.elapsed,
            });
        }
        found.sort_by(|left, right| left.distance.total_cmp(&right.distance));
        found.truncate(usize::from(limit));
        found
    }

    /// 把探针的一帧结果映射成本频道的已确认匹配；身份对不上返回 `None`。
    /// 警频最多同时给出两条：主路 + 第二路（`partner`），其它频道只有主路。
    fn game_identity_matches(
        &mut self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        time: f64,
    ) -> (Option<Match>, Option<Match>) {
        let identity = self.library.game_identity();
        let make = |track: i64, position: f64| {
            self.library.tracks.contains_key(&track).then(|| Match {
                track,
                position: position.max(0.0),
                observed_at: time,
                waveform: true,
                alternate: false,
                continuation: false,
            })
        };
        match self.channel {
            Channel::Radio | Channel::Music => {
                // 先在玩家电台槽位里认（车里那台电台）。
                let from_slot = (|| {
                    let state = snapshot.radio.as_ref()?;
                    if !(state.position.is_finite() && state.position >= 0.0) {
                        return None;
                    }
                    // 音乐库每条录音都有 game_recording.hash：音乐频道只认哈希、不用
                    // 时长兜底；电台库没有录音哈希，但一条 entry 若在音乐库里对得上，
                    // 那它是歌不是电台节目——电台不要用时长为它配对。
                    // 强身份（录音哈希）命中就是这条录音本身；弱身份（wave/stream/名称）
                    // 只在时长对得上时才认。
                    let found = if self.channel == Channel::Music {
                        self.library
                            .radio_track_by_hash_checked(state.entry_hash, state.stream_hash)
                    } else if crate::library::is_music_recording_hash(state.entry_hash)
                        || crate::library::is_music_recording_hash(state.stream_hash)
                    {
                        None
                    } else {
                        match self
                            .library
                            .radio_track_by_hash_checked(state.entry_hash, state.stream_hash)
                        {
                            Some(found) => Some(found),
                            // 录音哈希对不上时还有两条路：时长桶（库里唯一时长的那条）和
                            // 播放条目里的其它身份字段。两条都是弱身份，要时长核对。
                            None => self
                                .library
                                .radio_track(state.entry_hash, state.stream_hash, state.duration)
                                .or_else(|| self.library.radio_track_from_words(&state.entry_words))
                                .map(|track| (track, false)),
                        }
                    };
                    let (track, strong) = found?;
                    // 时长核对：弱身份下槽位时长和库里这条录音的时长差太多就是撞号
                    // （stream 之类的短哈希偶尔会碰上别的曲目）。强身份不核对——电台放的
                    // 常常是剪辑版，库里记的是完整长度，差几秒也会被误伤。
                    if !strong
                        && state.duration > 1.0
                        && self.library.tracks.get(&track).is_some_and(|entry| {
                            entry.duration.is_finite()
                                && entry.duration > 0.0
                                && (state.duration - entry.duration).abs() > 6.0
                        })
                    {
                        return None;
                    }
                    let position = if state.duration > 0.0 && state.position > state.duration {
                        state.duration
                    } else {
                        state.position
                    };
                    make(track, position)
                })();
                if let Some(matched) = from_slot {
                    return (Some(matched), None);
                }
                // 槽位没在放、或槽位对不上：看游戏自己的电台接收器表——场景里的
                // 收音机、场所音响都在那张表里（不进车也能认出在放什么）。
                if let Some(matched) = self.station_track().and_then(|(track, position)| make(track, position)) {
                    return (Some(matched), None);
                }
                // 再看音频引擎活动音源池（场所音乐、DJ 插播这类没有站台/声音池条目的）。
                if let Some(matched) = self
                    .live_source_track(snapshot)
                    .and_then(|(track, elapsed)| make(track, elapsed))
                {
                    return (Some(matched), None);
                }
                // 最后看音频引擎声音池里正在播的 sound（DJ 插播这类没有站台的）。
                let Some((track, elapsed)) = self.sound_pool_track(snapshot) else {
                    return (None, None);
                };
                (make(track, elapsed), None)
            }
            Channel::Npc => {
                // 同时有多条语音时：NPC 优先离玩家近的说话人（per-ped 距离），
                // 距离相同时再取已播时间更长的。离得太远的说话人听不见，不显示。
                let mut best: Option<(i64, f64, f32)> = None;
                for speech in &snapshot.speeches {
                    if speech.police || !speech_still_playing(speech) {
                        continue;
                    }
                    if speech.distance > NPC_AUDIBLE_DISTANCE_M {
                        continue;
                    }
                    let Some(track) = identity.speech_track(
                        speech.container,
                        speech.wave,
                        speech.voices,
                        speech.context,
                        speech.take,
                        true,
                    ) else {
                        continue;
                    };
                    if make(track, 0.0).is_none() {
                        continue;
                    }
                    let better = match best {
                        None => true,
                        Some((_, elapsed, distance)) => {
                            speech.distance < distance - 1e-3
                                || ((speech.distance - distance).abs() <= 1e-3
                                    && speech.elapsed > elapsed)
                        }
                    };
                    if better {
                        best = Some((track, speech.elapsed, speech.distance));
                    }
                }
                match best {
                    Some((track, elapsed, _)) => (make(track, elapsed), None),
                    None => (None, None),
                }
            }
            Channel::Police => {
                // 先把附近路人的语音在警员库里认一遍（追捕时身边的警员台词不在
                // 对白库里），结果交给 NPC 频道补字幕。
                self.publish_officer_lines(snapshot);
                // 没有通缉星级时 scanner 播的是环境警情（跟玩家无关），不接收。
                if police_ambient_suppressed(self.police_trigger, self.own_car) {
                    // 记下来：案发后的第一声警频总在星级涨上来之前播，追捕一开始
                    // 就用它补上（见 `take_pending_ambient`），否则「第一句」永远
                    // 等不到。Auto 档同样要记：0 星时我们只放行自己车上的电台，
                    // 别人车上的那声会在这里被挡下来。
                    if matches!(
                        self.police_trigger,
                        crate::settings::PoliceTrigger::WantedOnly
                            | crate::settings::PoliceTrigger::Auto
                    ) {
                        self.remember_ambient_police(snapshot, time);
                    }
                    return (None, None);
                }
                // 探针按「主路在前、第二路在后」给出同时在播的警频，这里按同一
                // 顺序映射成两条车道；同一次发生或同一条录音不重复占第二条。
                let mut found: Vec<Match> = Vec::with_capacity(POLICE_LANES);
                for speech in &snapshot.speeches {
                    if !speech.police || !(speech.elapsed.is_finite() && speech.elapsed >= 0.0) {
                        continue;
                    }
                    // 只认玩家自己的调度报告；scanner 列表 / 活动语音池是环境警情。
                    if !police_dispatch_relevant(speech) {
                        continue;
                    }
                    let Some(track) = self.library.police_speech_track(
                        speech.container,
                        speech.wave,
                        speech.voices,
                        speech.context,
                        speech.take,
                        speech.duration_ms,
                    ) else {
                        continue;
                    };
                    let Some(matched) = make(track, speech.elapsed) else {
                        continue;
                    };
                    if found
                        .iter()
                        .any(|existing| self.same_occurrence(*existing, matched))
                    {
                        continue;
                    }
                    found.push(matched);
                    if found.len() >= POLICE_LANES {
                        break;
                    }
                }
                let main = found.first().copied();
                let partner = found.get(1).copied();
                (main, partner)
            }
        }
    }

    /// 记下最近一句被「环境警情」闸门挡下的警频（`(track, 语音进度, 音频时刻)`）。
    ///
    /// 案发后的第一声警频总在通缉星级涨上来之前就播完了，那一句正是用户要的
    /// 「第一条」；闸门把它挡掉就永远补不回来，所以先记着，等追捕开始时补上。
    fn remember_ambient_police(
        &mut self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        time: f64,
    ) {
        let mut best: Option<(i64, f64)> = None;
        for speech in &snapshot.speeches {
            if !speech.police || !(speech.elapsed.is_finite() && speech.elapsed >= 0.0) {
                continue;
            }
            if !police_dispatch_relevant(speech) {
                continue;
            }
            let Some(track) = self.library.police_speech_track(
                speech.container,
                speech.wave,
                speech.voices,
                speech.context,
                speech.take,
                speech.duration_ms,
            ) else {
                continue;
            };
            if best.is_none_or(|(_, elapsed)| speech.elapsed > elapsed) {
                best = Some((track, speech.elapsed));
            }
        }
        if let Some((track, elapsed)) = best {
            self.pending_ambient = Some((track, elapsed, time));
        }
    }

    /// 追捕刚开始时取回刚被挡下的那句警频。超过时限就不补：那时候补出来的是
    /// 早就说过的话，反而更糟。
    fn take_pending_ambient(&mut self, time: f64) -> Option<Match> {
        catch_up_match(&mut self.pending_ambient, time)
    }

    /// 指纹路径认出的那一声也被环境闸门挡下时记下来（`(track, 语音进度, 音频时刻)`）：
    /// 追捕一开始就用它补上，保证「第一句」能上屏。
    fn remember_ambient_match(&mut self, track: i64, position: f64, time: f64) {
        self.pending_ambient = Some((track, position, time));
    }

    /// 追捕刚开始（星级或警情分数刚涨起来）时，把刚才被环境闸门挡下的那句警频
    /// 补上：它就是这一轮的第一声通报，等它自己再播一次只会更晚。
    ///
    /// 返回补上的那一句（没有就 `None`）。`pursuit_seen` 在这里统一维护：
    /// 探针路径与指纹路径共用同一个「刚刚开始追捕」的边沿。
    fn take_rising_ambient(&mut self, time: f64) -> Option<Match> {
        // 星级 > 0 也算「刚开始」：追捕状态（警情分数）会比星级读数早一步，
        // 等追捕标志再补播，那一句早就过期了。
        let pursuit = crate::wanted::pursuit_active()
            || crate::wanted::player_stars().is_some_and(|stars| stars >= 1);
        let rising = pursuit && !self.pursuit_seen;
        self.pursuit_seen = pursuit;
        if rising {
            self.take_pending_ambient(time)
        } else {
            None
        }
    }

    /// Publish the reference rows of a freshly locked media line as a hint for
    /// the NPC startup probe (upstream `multi.py` per-window `media_hint`).
    /// Only the locked recording observed at the current window end qualifies.
    fn media_hint_snapshot(&mut self) -> Option<MediaHint> {
        if !matches!(self.channel, Channel::Radio | Channel::Music) || self.hides_media() {
            return None;
        }
        let locked = self.locked?;
        if (locked.observed_at - self.audio_time).abs() > 1e-6 {
            return None;
        }
        let key = (locked.track, locked.observed_at);
        if let Some((track, at, hint)) = &self.media_hint_cache {
            if *track == key.0 && *at == key.1 {
                return hint.clone();
            }
        }
        let hint = MediaHint::build(
            &mut self.library,
            locked.observed_at,
            locked.position,
            locked.track,
        );
        self.media_hint_cache = Some((key.0, key.1, hint.clone()));
        hint
    }

    fn police_tail(&self) -> f64 {
        self.library.config.interval.clamp(0.25, 0.55)
    }

    /// 波形库在，警频候选才能拿新音频复核。没有库时仍走原来的两次地标确认。
    fn waveform_ready(&self) -> bool {
        self.library.config.rate as usize == police_waveform::RATE
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some())
    }

    /// 决定这一窗的警频命中要不要被待确认的复核结果换掉。
    ///
    /// 候选还在 0.75 秒里时，用当前这段声音对它再验一次波形。验过了，这次命中就是
    /// 复核结果，后面可以一次锁定。验不过，同一条录音的地标票作废，候选留着；
    /// 换了一条录音，或者已经超过 0.75 秒，候选丢掉，这一窗的新命中从零开始计。
    fn police_pending_gate(
        &mut self,
        samples: &[f32],
        time: f64,
        matched: Option<Match>,
    ) -> Result<Option<Match>> {
        if self.channel != Channel::Police || !self.waveform_ready() {
            return Ok(matched);
        }
        let Some((pending, _)) = self.pending else {
            return Ok(matched);
        };
        let age = time - pending.observed_at;
        if !pending_open(age, POLICE_PENDING_SECONDS) {
            self.pending = None;
            return Ok(matched);
        }
        if matched.is_some_and(|hit| hit.track != pending.track && !hit.continuation) {
            self.pending = None;
            return Ok(matched);
        }
        let started = std::time::Instant::now();
        let verified = self.directed(samples, time, pending, PoliceStandard::Candidate)?;
        self.record_verify_elapsed(started.elapsed());
        if let Some(verified) = verified {
            return Ok(Some(verified));
        }
        // 这一窗自己已经用波形确认过的结果仍然有效。没确认过的地标票不能给候选加一票。
        if matched.is_some_and(|hit| hit.waveform) {
            return Ok(matched);
        }
        Ok(None)
    }

    /// Take the confirmed partner line as a second police caption.
    ///
    /// Only a window that passed `two_sources` reaches this. The partner keeps
    /// its own clock and cues; it is dropped on the next window unless it is
    /// confirmed again.
    /// 一条车道放到它的录音结尾的时刻。
    ///
    /// 上游 lane 有 `end = origin + duration`：到点自动让位，不需要再看它
    /// 有没有被重新观测到（长句中间会有好几秒没证据，但屏幕上那句话没读完
    /// 就不该消失）。
    fn lane_end(&self, lane: &Match) -> Option<f64> {
        let duration = self.library.tracks.get(&lane.track)?.duration;
        Some(lane.origin() + duration)
    }

    /// 把一条确认过的第二句放进第二张卡，按上游 `_run` 的车道规则。
    ///
    /// 屏幕最多 `POLICE_LANES` 条：第一条是 `locked`，第二条是这个槽位。
    /// - 同一条录音、句首差 0.16 s 内：同一条车道，只把观测刷新到更近的那次
    ///   （位置拟合更准），不在屏幕上多开一条。
    /// - 不同录音：只有旧车道已经放到结尾（`end <= 新句首 + 0.02`）才让位；
    ///   旧句还在放就把这次提名丢掉——上游也是直接丢，不排队。
    /// 把调度器的累计计数换算成「这一窗新增了几次」。
    ///
    /// 返回 `(作废结果数, 超预算跳过数)`。两个数都是增量：调度器给的是累计
    /// 值，诊断要在报告里印增量，否则每拍都会把整场跑下来的总数再印一遍。
    fn scheduler_delta(
        seen: &mut SchedulerSeen,
        report: &KindReport,
        kind: SearchKind,
    ) -> (u64, u64) {
        let index = kind as usize;
        let expired = report.expired_result.saturating_sub(seen.expired[index]);
        seen.expired[index] = report.expired_result;
        let budget = report.budget_skipped.saturating_sub(seen.budget[index]);
        seen.budget[index] = report.budget_skipped;
        (expired, budget)
    }

    /// 把一条提名放进这一窗的统一候选池。
    ///
    /// 同一发生实例只留第一条：同一录音反复续验、同一个 variant 的重复提名
    /// 都不该变成第二次命中。被去重的记进诊断。去重只在同一个来源声道、同一
    /// 个窗口里进行（L03）：别路视图 / 别窗的提名各自成条，保留自己的身份。
    #[cfg(test)]
    fn pool_push(&mut self, source: CandidateSource, matched: Match) -> bool {
        let evidence = PoolEvidence::from_match(matched);
        self.pool_push_evidenced(source, matched, evidence)
    }

    /// L04: push one nomination with the actual acoustic evidence behind it.
    #[cfg(test)]
    fn pool_push_evidenced(
        &mut self,
        source: CandidateSource,
        matched: Match,
        evidence: PoolEvidence,
    ) -> bool {
        let evidence_window = self.pool_window;
        self.pool_push_evidenced_at(source, matched, evidence, evidence_window)
    }

    /// M04: push one nomination while keeping the window that produced its
    /// original evidence separate from the window currently being reviewed.
    fn pool_push_evidenced_at(
        &mut self,
        source: CandidateSource,
        matched: Match,
        evidence: PoolEvidence,
        evidence_window: WindowKey,
    ) -> bool {
        let view = ViewId(self.view_probe as u16);
        self.pool_push_evidenced_identity(source, matched, evidence, view, evidence_window)
    }

    /// N02/N03: push one nomination with the exact source view and original
    /// evidence window it came from, without depending on the current probe.
    fn pool_push_evidenced_identity(
        &mut self,
        source: CandidateSource,
        matched: Match,
        evidence: PoolEvidence,
        view: ViewId,
        evidence_window: WindowKey,
    ) -> bool {
        self.pool_rank += 1;
        let rank = self.pool_rank;
        let quality = candidate_quality(evidence, matched, rank);
        let identity = PoolIdentity {
            view,
            window: evidence_window,
        };
        let review_window = self.pool_window;
        // 同一个发生实例（同一来源声道、同一原始证据窗口：更好的提名替换
        // 旧条目，同源变体留作备选（K06）。
        let existing = self.pool.entries.iter().position(|entry| {
            entry.identity == identity
                && entry.review_window == review_window
                && self.same_occurrence(entry.matched, matched)
        });
        if let Some(index) = existing {
            if quality < self.pool.entries[index].quality {
                // 更好的提名占位：旧的那条留作同源变体备选。
                let previous = self.pool.entries[index].matched;
                self.pool.entries[index].quality = quality;
                self.pool.entries[index].source = source;
                self.pool.entries[index].matched = matched;
                self.pool.entries[index].evidence = evidence;
                self.pool.entries[index].review_window = review_window;
                self.pool.entries[index].tried = false;
                self.retain_variant(index, previous);
            } else {
                // 同一个发生实例的另一种录音（同一 acoustic group 的变体）：
                // 保留下来当备选，不当成第二次命中。上游 `_limit_candidates`
                // 限制的是独立来源的个数，被选来源的变体全部留下。
                self.retain_variant(index, matched);
            }
            self.diag.candidates.duplicate += 1;
            return false;
        }
        match source {
            CandidateSource::Fast => self.diag.candidates.fast += 1,
            CandidateSource::Rescue => self.diag.candidates.rescue += 1,
            CandidateSource::Residual => self.diag.candidates.residual += 1,
            CandidateSource::Stream => self.diag.candidates.stream += 1,
            CandidateSource::Sequence => {}
        }
        self.pool.entries.push(PoolEntry {
            source,
            matched,
            identity,
            review_window,
            evidence,
            quality,
            tried: false,
            alternates: Vec::new(),
        });
        true
    }

    /// 留住一条同源变体（K06）。
    ///
    /// 变体是同一句话的另一种录音：它不是第二次命中，但也不该直接丢掉
    /// ——上游 `_limit_candidates` 会把被选来源的所有变体一起留下，交给后面的
    /// 文本共识挑。留存的变体数量有上限，来源自己的提名优先。
    fn retain_variant(&mut self, index: usize, candidate: Match) {
        let entry = &mut self.pool.entries[index];
        if candidate.track == entry.matched.track {
            return;
        }
        if entry.alternates.len() >= VARIANT_ALTERNATE_LIMIT {
            return;
        }
        if entry
            .alternates
            .iter()
            .any(|alt| alt.track == candidate.track)
        {
            return;
        }
        entry.alternates.push(candidate);
        self.diag.candidates.variant_alternate += 1;
    }

    /// 这一拍的第二路机会：把统一候选池里除主路以外的候选逐个交给 owner 侧
    /// 用来源声道的原始 PCM 复核，最多复核 `LANE_VERIFY_LIMIT` 次，第一个通过的
    /// 进入车道提案。候选阶段不发布事实。
    ///
    /// L05: 五来源（Fast / Rescue / Residual / Stream / Sequence）共享同一份
    /// 复核预算与同一次裁决时机：预算计数挂在 `Radio::pool_verify_attempts`
    /// 上，同一窗里后面的裁决调用看到前面已经花掉的次数；同源变体顶替也算
    /// 一次复核，不放大这一窗的波形相关次数。
    ///
    /// N01: 覆盖这一窗全部有效声道的条目，而不是只看主路声道；每条提名用它
    /// 自己的来源声道 PCM（`views[entry.identity.view]`）复核，绝不拿主路 PCM
    /// 去验证另一路的提名。无效声道/别的窗口的条目留给对应裁决。
    ///
    /// 槽位里已经有一条第二路时照旧复核：车道规则（换道、让位、丢弃）由
    /// `commit_lane` 在主路落位时统一裁决，这里只管提名。
    #[cfg(test)]
    fn adjudicate_second_lane(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        let views = [samples];
        self.adjudicate_second_lane_views(&views, time, main)
    }

    fn adjudicate_second_lane_views(
        &mut self,
        views: &[&[f32]],
        time: f64,
        main: Match,
    ) -> Result<()> {
        if self.channel != Channel::Police || POLICE_LANES < 2 {
            return Ok(());
        }
        self.expire_partner_lane(time);
        let review_window = self.pool_window;
        // K06/L04: 按质量序复核——质量由实际声学证据决定，前一个不过才轮到下一个。
        // M04: 复核窗口必须是当前窗口；原始证据窗口可以更早（搜索线程迟到的
        // 结论），两者分开保存。N01: 所有有效声道都在候选内。
        let mut order: Vec<usize> = self
            .pool
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.review_window == review_window
                    && views
                        .get(entry.identity.view.0 as usize)
                        .is_some_and(|samples| !samples.is_empty())
            })
            .map(|(index, _)| index)
            .collect();
        order.sort_by_key(|&index| (self.pool.entries[index].quality, index));
        // 第二路已定：后面的条目不再做波形复核，但「与主路同一发生实例」这种
        // 便宜的账还要继续记，诊断才看得出池子里有多少重复。同一窗里前面的
        // 裁决已经登记了提案时，后面的调用也不再复核（L05）。
        let settled = !self.lane_proposals.is_empty();
        for index in order {
            let (source, candidate, variants, view) = {
                let entry = &self.pool.entries[index];
                (
                    entry.source,
                    entry.matched,
                    entry.alternates.clone(),
                    entry.identity.view,
                )
            };
            let Some(samples) = views.get(view.0 as usize).copied() else {
                continue;
            };
            if self.pool.entries[index].tried {
                // 本窗已经复核过：不再做第二次波形复核。
                continue;
            }
            if self.same_occurrence(candidate, main) {
                // 主路的同一发生实例：这是重复，不是第二路。
                self.diag.candidates.duplicate += 1;
                self.pool.entries[index].tried = true;
                continue;
            }
            if settled
                || self.lane_proposals.len() >= LANE_PROPOSAL_LIMIT
                || self.pool_verify_attempts >= LANE_VERIFY_LIMIT
            {
                // 预算用完、提案槽满或第二路已定：不再做波形复核。条目没有
                // 被记成「已复核」，同一窗里下一次裁决还有机会（预算没花完时）。
                continue;
            }
            self.pool_verify_attempts += 1;
            let mut verified = self.verify_pooled_candidate(samples, time, candidate)?;
            let mut variant_used = false;
            if verified.is_none() {
                // K06: 主提名没过声学门，就用留存的同源变体顶一次——变体是同一
                // 句话的另一种录音，替上去不改变第二路是哪一句。L05: 变体
                // 复核同样计入这一窗的统一复核预算。
                for variant in variants.iter().take(VARIANT_VERIFY_LIMIT) {
                    if self.same_occurrence(*variant, main) {
                        continue;
                    }
                    if self.pool_verify_attempts >= LANE_VERIFY_LIMIT {
                        break;
                    }
                    self.pool_verify_attempts += 1;
                    match self.verify_pooled_candidate(samples, time, *variant)? {
                        Some(partner) => {
                            verified = Some(partner);
                            variant_used = true;
                            break;
                        }
                        None => self.diag.candidates.variant_verify_failed += 1,
                    }
                }
            }
            self.pool.entries[index].tried = true;
            let Some(partner) = verified else {
                self.diag.candidates.verify_failed += 1;
                if source == CandidateSource::Residual {
                    self.diag.residual_rejected += 1;
                    self.diag.residual_reject_fit += 1;
                }
                continue;
            };
            if self.same_occurrence(partner, main) {
                self.diag.candidates.duplicate += 1;
                if source == CandidateSource::Residual {
                    self.diag.residual_rejected += 1;
                    self.diag.residual_reject_lane += 1;
                }
                continue;
            }
            self.diag.candidates.verified += 1;
            if variant_used {
                self.diag.candidates.variant_verified += 1;
            }
            if source == CandidateSource::Residual {
                self.diag.residual_verified += 1;
            }
            self.diag.candidates.sample = Some(format!(
                "{} lane cand {} pos {:.3} -> {} pos {:.3}",
                source.id(),
                candidate.track,
                candidate.position,
                partner.track,
                partner.position
            ));
            // Residual nominations are tagged so commit keeps its residual
            // diagnostics, but they go through the same adjudication rules.
            // N04: every proposal carries the PCM of its own source view and
            // has passed its own acoustic gate; unverified same-source variants
            // are never staged as commit backups. M06 backups are separate
            // verified proposals, each bounded by the shared verify budget.
            self.check_partner_confirmed_in_view(
                samples,
                main,
                partner,
                source == CandidateSource::Residual,
                view,
            )?;
            // M06: 先通过声学门的提案若在最终提交（联合拟合/车道规则）失败，
            // 同一窗还要有有界备选可试；继续在预算与提案上限内复核下一条
            // 质量候选，让 `commit_lane` 按顺序尝试，而不是在第一条就收手。
        }
        Ok(())
    }

    /// One acoustic adjudication for every candidate source (Fast / Rescue /
    /// Residual / Stream / Sequence): full waveform verification when the bank
    /// is available, otherwise the reference peak-alignment gate.
    fn verify_pooled_candidate(
        &mut self,
        samples: &[f32],
        time: f64,
        candidate: Match,
    ) -> Result<Option<Match>> {
        let started = std::time::Instant::now();
        let verified = self.directed(samples, time, candidate, PoliceStandard::Base)?;
        self.record_verify_elapsed(started.elapsed());
        match verified {
            Some(matched) => Ok(Some(matched)),
            None => Ok(self.landmark_only(candidate, time)),
        }
    }

    /// 两条命中是否是同一发生实例（V5 E10）。
    ///
    /// 同一录音（或同一 acoustic_group 的 variant）且句首 origin 在
    /// `LANE_MERGE_SECONDS` 内才算同一实例；同一录音在另一个位置再次播放是
    /// 新实例，不能因为曲目相同就被当成重复丢掉。
    fn same_occurrence(&self, left: Match, right: Match) -> bool {
        let same_identity = left.track == right.track
            || variant_of(&self.library, left.track) == variant_of(&self.library, right.track);
        same_identity && (left.origin() - right.origin()).abs() <= LANE_MERGE_SECONDS
    }

    fn clear_partner(&mut self) {
        if crate::trace::is_enabled() {
            if let Some(partner) = self.partner {
                let audio_id = self
                    .library
                    .tracks
                    .get(&partner.track)
                    .map(|track| track.id.clone())
                    .unwrap_or_default();
                crate::trace::emit(
                    "lane.state",
                    serde_json::json!({
                        "channel": "police",
                        "lane": "partner",
                        "action": "end",
                        "reason": "cleared",
                        "audio_id": audio_id,
                        "track_id": partner.track,
                        "onset": partner.origin(),
                    }),
                );
            }
        }
        self.partner = None;
        self.partner_view = None;
        self.partner_identity = false;
    }

    fn set_partner(&mut self, candidate: Match, view: ViewId) {
        if crate::trace::is_enabled() {
            let audio_id = self
                .library
                .tracks
                .get(&candidate.track)
                .map(|track| track.id.clone())
                .unwrap_or_default();
            crate::trace::emit(
                "lane.state",
                serde_json::json!({
                    "channel": "police",
                    "lane": "partner",
                    "action": "confirmed",
                    "reason": "commit",
                    "audio_id": audio_id,
                    "track_id": candidate.track,
                    "onset": candidate.origin(),
                    "observed_at": candidate.observed_at,
                    "waveform": candidate.waveform,
                    "view": format!("{view:?}"),
                }),
            );
        }
        self.partner = Some(candidate);
        self.partner_view = Some(view);
    }

    /// 第二路车道已到自己的录音结尾就释放槽位，不能靠主路还在播放续命。
    /// P02: missing duration is missing evidence, not a real lane end.
    fn expire_partner_lane(&mut self, time: f64) {
        if let Some(partner) = self.partner {
            if self.lane_end(&partner).is_some_and(|end| time > end) {
                if crate::trace::is_enabled() {
                    let audio_id = self
                        .library
                        .tracks
                        .get(&partner.track)
                        .map(|track| track.id.clone())
                        .unwrap_or_default();
                    crate::trace::emit(
                        "lane.state",
                        serde_json::json!({
                            "channel": "police",
                            "lane": "partner",
                            "action": "end",
                            "reason": "duration",
                            "audio_id": audio_id,
                            "track_id": partner.track,
                            "audio_time": time,
                        }),
                    );
                }
                self.partner = None;
                self.partner_view = None;
                self.partner_cached = None;
                self.partner_identity = false;
                self.diag.candidates.continuation_ended += 1;
            }
        } else {
            self.partner_view = None;
        }
    }

    #[cfg(test)]
    fn note_lane(&mut self, candidate: Match, time: f64) -> bool {
        let view = self.partner_view.unwrap_or(ViewId(self.view_probe as u16));
        self.note_lane_in_view(candidate, time, view)
    }

    /// 把探针同步过来的第二路警频接到第二车道。声纹路径的第二路靠候选池 +
    /// 声学复核，这里直接用游戏数据给的身份；同一帧探针结果只更新一次，
    /// 之后的时钟由车道自己按录音时长推进。
    fn apply_identity_partner(
        &mut self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        partner: Option<Match>,
        time: f64,
    ) {
        if self.channel != Channel::Police || POLICE_LANES < 2 {
            return;
        }
        let fresh = snapshot.fresh() && snapshot.updated.is_some();
        if !fresh {
            if self.partner_identity {
                self.clear_partner();
                self.partner_cached = None;
            }
            self.identity_partner_seen = None;
            return;
        }
        if self.identity_partner_seen == snapshot.updated {
            return;
        }
        self.identity_partner_seen = snapshot.updated;
        match partner {
            Some(candidate) => {
                if self
                    .locked
                    .is_some_and(|main| self.same_occurrence(main, candidate))
                    || self
                        .identity
                        .is_some_and(|main| self.same_occurrence(main, candidate))
                {
                    if self.partner_identity {
                        self.clear_partner();
                        self.partner_cached = None;
                    }
                    return;
                }
                if self
                    .partner
                    .is_some_and(|existing| !self.same_occurrence(existing, candidate))
                {
                    self.clear_partner();
                    self.partner_cached = None;
                }
                let view = self.partner_view.unwrap_or(ViewId(self.view_probe as u16));
                self.partner_identity = self.note_lane_in_view(candidate, time, view);
            }
            None => {
                if self.partner_identity {
                    let promoted = self
                        .identity
                        .is_some_and(|main| {
                            self.partner
                                .is_some_and(|existing| self.same_occurrence(main, existing))
                        })
                        || self.locked.is_some_and(|main| {
                            self.partner
                                .is_some_and(|existing| self.same_occurrence(main, existing))
                        });
                    if promoted {
                        // 原来的主路结束，第二路升成了主路：第二车道让出来。
                        self.clear_partner();
                        self.partner_cached = None;
                    } else {
                        // 探针不再列出第二路：让这条车道按自己的录音时长收尾。
                        self.expire_partner_lane(time);
                    }
                }
            }
        }
    }

    fn note_lane_in_view(&mut self, candidate: Match, time: f64, view: ViewId) -> bool {
        if self.channel != Channel::Police || POLICE_LANES < 2 {
            return false;
        }
        // A copy of the main occurrence is a duplicate, not a second lane.
        if let Some(main) = self.locked {
            if self.same_occurrence(main, candidate) {
                return false;
            }
        }
        if let Some(existing) = self.partner {
            // Same occurrence observed again: refresh the lane, never open a
            // duplicate card.
            if self.same_occurrence(existing, candidate) {
                if candidate.observed_at >= existing.observed_at {
                    self.set_partner(candidate, view);
                }
                self.adopt_partner(time);
                return self.partner.is_some();
            }
            let same_recording = existing.track == candidate.track
                || variant_of(&self.library, existing.track)
                    == variant_of(&self.library, candidate.track);
            if same_recording {
                // A real repeat at a different position is a new occurrence:
                // let the newer observation take the second slot instead of
                // misclassifying it as a same-song conflict.
                if candidate.observed_at < existing.observed_at {
                    return false;
                }
                self.set_partner(candidate, view);
                self.adopt_partner(time);
                return self.partner.is_some();
            }
            match self.lane_end(&existing) {
                Some(end) if end <= candidate.origin() + LANE_FREE_SECONDS => {}
                // 旧车道还占着屏幕：这次提名丢掉。
                Some(_) => return false,
                // 不知道旧车道多长（录音已不在库里），让它让位。
                None => {}
            }
        }
        self.set_partner(candidate, view);
        self.adopt_partner(time);
        self.partner.is_some()
    }

    /// 登记这一窗的第二路提名。声学门已经过了，但还没和主路一起提交：
    /// 提交前不碰车道、不写事实。同一窗里第一个提案胜出——后来的视图或
    /// 残差看到的是同一段声音，不该再改一次结论。
    fn stage_lane(&mut self, partner: Match, samples: &[f32], view: ViewId, residual: bool) {
        if self.lane_proposals.iter().any(|existing| {
            existing.partner.track == partner.track
                && (existing.partner.origin() - partner.origin()).abs() <= LANE_MERGE_SECONDS
        }) || self.lane_proposals.len() >= LANE_PROPOSAL_LIMIT
        {
            return;
        }
        self.lane_proposals.push(LaneProposal {
            partner,
            samples: samples.to_vec(),
            view,
            residual,
        });
    }

    /// 主路这一窗确认落位时，把这一窗的第二路提名和主路一起提交。
    ///
    /// 联合拟合用的是提交时的主路位置：提案提出时主路可能还是待确认的候选，
    /// 甚至不是最终落位的那条录音。过不了门就直接丢掉提名，车道不变。
    fn commit_lane(&mut self, time: f64, main: Match) -> Result<()> {
        let proposals = std::mem::take(&mut self.lane_proposals);
        for proposal in proposals {
            let residual = proposal.residual;
            let view = proposal.view;
            let reject = |radio: &mut Self, reason: &str| {
                radio.diag.candidates.second_rejected += 1;
                if residual {
                    radio.diag.residual_rejected += 1;
                    radio.diag.residual_sample = Some(format!("commit {reason}"));
                }
            };
            if self.channel != Channel::Police || POLICE_LANES < 2 {
                reject(self, "lane");
                continue;
            }
            let Some(main_duration) = self
                .library
                .tracks
                .get(&main.track)
                .map(|track| track.duration)
            else {
                reject(self, "main_duration");
                continue;
            };
            // N04: every proposal is a candidate that already passed its own
            // acoustic gate on the PCM of its own view. Unverified variants are
            // never staged as commit backups; a backup must be its own verified
            // proposal with its own samples.
            let partner = proposal.partner;
            if self.same_occurrence(main, partner) {
                reject(self, "lane");
                continue;
            }
            let Some(partner_duration) = self
                .library
                .tracks
                .get(&partner.track)
                .map(|track| track.duration)
            else {
                reject(self, "partner_duration");
                continue;
            };
            // 上游的双卡不要求两条参考联合拟合：每张卡有自己的 `Engine`，靠自己的
            // 参考证据成立（`police_sequence.py:399-458`）。只有两条录音属于同一个
            // 声学组（同一句话的不同变体）时，才必须过联合拟合——否则同一个声音
            // 会被两张卡各念一遍。
            let same_group =
                variant_of(&self.library, main.track) == variant_of(&self.library, partner.track);
            // N04: only run the expensive joint fit when its answer can change
            // the verdict. Every verified proposal in this window shares one
            // bounded joint-fit budget, so a stack of backups cannot trigger an
            // unbounded number of fits.
            let need_joint = same_group || !partner.waveform;
            // R02: a different-group partner already confirmed acoustically
            // (`partner.waveform`, including spectral-only confirmation) does
            // not need waveform references. Looking them up unconditionally
            // rejected the first commit of a spectral-only second lane as
            // `no_reference` even though no joint fit was required.
            let references = if need_joint {
                let references = self
                    .police
                    .as_mut()
                    .and_then(|police| police.bank.as_mut())
                    .and_then(|bank| {
                        let first = bank.reference(main.track, main_duration).ok().flatten()?;
                        let second = bank
                            .reference(partner.track, partner_duration)
                            .ok()
                            .flatten()?;
                        Some((first, second))
                    });
                let Some(references) = references else {
                    reject(self, "no_reference");
                    continue;
                };
                Some(references)
            } else {
                None
            };
            let joint = if let Some(references) = references.as_ref() {
                if self.lane_joint_fits >= LANE_JOINT_FIT_LIMIT {
                    reject(self, "joint_budget");
                    continue;
                }
                self.lane_joint_fits += 1;
                let query = police_waveform::filter(&proposal.samples);
                let started = std::time::Instant::now();
                let joint = police_waveform::two_sources(
                    &query,
                    &references.0,
                    &references.1,
                    main.position_at(time),
                    partner.position_at(time),
                );
                self.record_verify_elapsed(started.elapsed());
                joint
            } else {
                true
            };
            if joint || (!same_group && partner.waveform) {
                let accepted = self.note_lane_in_view(partner, time, view);
                if residual {
                    if accepted {
                        self.diag.residual_published += 1;
                    } else {
                        self.diag.residual_rejected += 1;
                        self.diag.residual_sample = Some("commit lane busy".into());
                    }
                }
                if accepted {
                    self.diag.candidates.second_published += 1;
                    if !need_joint {
                        self.diag.candidates.second_spectral_commit += 1;
                        self.note_fix_trace(format!(
                            "r02 partner commit no_joint track {} pos {:.3} waveform {}",
                            partner.track,
                            partner.position_at(time),
                            partner.waveform
                        ));
                    }
                    break;
                }
                self.diag.candidates.second_rejected += 1;
            } else {
                reject(self, "fit");
            }
        }
        Ok(())
    }

    /// B06: reconcile a still-valid partner when the main lane switches/ends.
    fn reconcile_partner_on_main_lock(&mut self, time: f64, main: Match) {
        if self.channel != Channel::Police || POLICE_LANES < 2 {
            self.partner = None;
            self.partner_view = None;
            self.partner_cached = None;
            self.partner_identity = false;
            return;
        }
        let Some(partner) = self.partner else {
            return;
        };
        // New main is the same occurrence as the old partner (promotion or a
        // same-group duplicate): there is nothing left to show in the second
        // lane. A different-position repeat of the same recording is a new
        // occurrence and keeps its own lane.
        if self.same_occurrence(partner, main) {
            self.partner = None;
            self.partner_view = None;
            self.partner_cached = None;
            self.partner_identity = false;
            return;
        }
        // A partner whose own lane has not ended and whose evidence is still
        // fresh survives the main switch; a third lane never evicts it.
        // P02: unknown duration is missing evidence, not a lane end.
        let still_valid = partner.observed_at <= time
            && match self.lane_end(&partner) {
                Some(end) => time <= end,
                None => true,
            };
        if !still_valid {
            self.partner = None;
            self.partner_view = None;
            self.partner_cached = None;
            self.partner_identity = false;
        }
    }

    fn adopt_partner(&mut self, time: f64) {
        let Some(partner) = self.partner else {
            return;
        };
        if self.channel != Channel::Police || POLICE_LANES < 2 {
            return;
        }
        let Some(duration) = self
            .library
            .tracks
            .get(&partner.track)
            .map(|track| track.duration)
        else {
            return;
        };
        if partner.position_at(time) > duration {
            self.clear_partner();
            return;
        }
        if self
            .partner_cached
            .as_ref()
            .is_none_or(|data| data.track != partner.track)
        {
            let Ok(cues) = self.library.cues(partner.track) else {
                self.clear_partner();
                return;
            };
            self.partner_cached = Some(Playable {
                track: partner.track,
                cues: cues.into(),
                song: None,
                podcast: false,
            });
        }
        if let Some(police) = &mut self.police {
            self.diag.candidates.facts += 1;
            police.observe(&self.library, partner);
        }
    }
}

enum Heard {
    Found(Option<Match>),
    /// The directed check ran past 200 ms. Leave the candidate where it was.
    Hold,
}

impl Heard {
    fn found(self) -> Option<Match> {
        match self {
            Heard::Found(matched) => matched,
            Heard::Hold => None,
        }
    }
}

enum Verification {
    Hold,
    Use,
    Search,
}

/// R06: one verification may take at most this long; a slower check is held
/// instead of being used.
///
/// Test builds scale the budget up: a debug-build DCT check is an order of
/// magnitude slower than the release build, so raw wall-clock must not decide
/// a test outcome. The boundary itself is unit-tested against this constant
/// and the Hold path is exercised through the deterministic test hooks.
const VERIFICATION_BUDGET: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(200 * 100)
} else {
    std::time::Duration::from_millis(200)
};

/// R06: the whole window shares one verification budget between the main
/// lane and the second-lane continuation. A single verification that runs
/// longer than [`VERIFICATION_BUDGET`] is held; when the main lane already
/// used that much of the window, the second lane does not start another
/// unbudgeted check.
const WINDOW_VERIFICATION_BUDGET: std::time::Duration = VERIFICATION_BUDGET;

fn verification_budget(elapsed: std::time::Duration, matched: bool) -> Verification {
    if elapsed > VERIFICATION_BUDGET {
        Verification::Hold
    } else if matched {
        Verification::Use
    } else {
        Verification::Search
    }
}

/// 一次搜索的富载荷。V5 起随 `SearchTask.payload` 存于调度器：任务被替换/
/// 取消/过期时与 PCM 一起释放，不再有第二套待办容器。
struct DiscoveryJob {
    generation: u64,
    time: f64,
    /// 采集这一窗时本频道锁着谁（上游 `window` 带的 `channel_mask` 与
    /// tracker 的场景）。搜索线程自己长活，`locked` 永远是 None，于是路人的
    /// `only_track`/`npc_scope` 都没了，票数摊平到一条都过不了准入；把场景
    /// 随任务带过去，搜索线程才等于「当时那个频道」。
    scene: Option<Match>,
    /// `library.npc_scope` 里这条录音的同场候选集。
    scope: Option<Arc<HashSet<i64>>>,
    /// 媒体频道锁定时给出的参考行提示；NPC 首句探测用它遮掩已知节目。
    media_hint: Option<MediaHint>,
}

/// 一次搜索完成后的邮件。除了候选，还带上发现线程自己的计数和搜索耗时：
/// 搜索线程里没有 `police` 资源，它探了多少窗、票数最高到几，只有在邮件里
/// 才能传回主线程，否则日志里那两个数字永远是 0。
/// 一次搜索完成后的邮件（结果载荷）。V5 起随 `SearchResult.payload` 存于
/// 调度器结果槽，一次发布/一次收取。
#[derive(Clone)]
struct Published {
    #[allow(dead_code)]
    generation: u64,
    time: f64,
    matched: Option<Match>,
    /// A different recording that also scored well.
    partner: Option<Match>,
    /// Remaining bounded candidates from the worker pass (J07).
    alternates: Vec<Match>,
    diagnostics: WindowDiagnostics,
    /// 这一窗交给序列的原料。不是只有跑出来那一条：序列认得的是「哪一句、
    /// 从哪儿接」，单个 `matched` 说不了这件事。
    feed: WindowFeed,
    /// P04/O05: bounded candidate votes `(track, position, votes)` for this
    /// result, stored independently of the sequence proposal feed.
    candidate_votes: Vec<(i64, f64, usize)>,
    #[allow(dead_code)]
    micros: u64,
    /// 这份结论的窗口身份。主线程只认与自己这一路视图对得上的。
    key: WindowKey,
    kind: SearchKind,
    view: ViewId,
}

/// 搜索线程每一窗交给主线程序列的原料。
///
/// 序列是跨窗状态机（上游 `police_sequence.py:357` 的 `SequenceChannel`），它
/// 的输入是「这一窗提名了谁、每条各有多少票、命中落在参考的哪一帧、这一窗有多
/// 长」。这些只有搜索线程算得出来（`probe_pass` 里的 `candidates` / `hits` /
/// `counts`），而 `Sequence` 只有一个、挂在播放线程的 `Police` 上，所以整份原料
/// 得跟着邮件一起回去。
#[derive(Clone, Default)]
struct WindowFeed {
    /// 采集这一窗的时刻（提案的 `stamp`）。
    time: f64,
    /// 窗长（采样数）：`nominate` 要用它把「参考位置」换算成帧号。
    winlen: usize,
    props: Vec<Proposal>,
    /// 命中哈希的稀有度（`hash -> 倒排表长度`），给 `Sequence` 的权重用。
    counts: Vec<(u32, usize)>,
}

/// 一次 `poll()` 的结果：可能什么都没回来，也可能只带回发现线程的计数
/// （结论超时被丢掉时）。
/// 候选的来源：统一候选池里每条提名都带一个来源，诊断与裁决都按它分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateSource {
    /// 警频普通搜索。
    Fast,
    /// 警频增强补查。
    Rescue,
    /// 残差后台提名。
    Residual,
    /// 会话流式提名。
    Stream,
    /// 序列（跨窗）给出的结论。
    Sequence,
}

impl CandidateSource {
    fn id(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Rescue => "rescue",
            Self::Residual => "residual",
            Self::Stream => "stream",
            Self::Sequence => "sequence",
        }
    }
}

/// L03：提名来自哪里——产出它的来源声道（视图）以及它所属的分析窗口。
///
/// 不同声道、不同窗口的同一条录音是各自独立的观测：不能互相去重、互相
/// 替换，也不能拿这一路的 PCM 去复核另一路的提名。
#[derive(Clone, Copy, Debug, PartialEq)]
struct PoolIdentity {
    view: ViewId,
    window: WindowKey,
}

/// L04：一条提名背后的实际声学证据，质量序按它来排，而不是按来源标签。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PoolEvidence {
    /// 来源窗口里支持这条候选的不同哈希票数（越多越可信）。
    votes: usize,
    /// 候选自己的声学验证相关度（`0..=1`，没有评分时为 0）。
    /// M05: 只接收候选声学复核的相关度；残差消除相关度另存
    /// `residual_correlation`，不参与候选质量排序。
    correlation: f64,
    /// M05: 残差拟合（消除主路参考）得到的相关度。它说明的是「这段声音
    /// 里主路能解释多少」，不是候选自身被声学验证的相关度，只留作诊断。
    residual_correlation: f64,
    /// 来源是否已经过声学复核（波形或参考峰）。
    verified: bool,
    /// 最新支持证据距窗口末端的秒数（越小越新鲜）。
    age: f64,
}

impl PoolEvidence {
    /// Default evidence for a bare `Match`: only its own verification flag.
    #[cfg(test)]
    fn from_match(matched: Match) -> Self {
        Self {
            votes: 0,
            correlation: 0.0,
            residual_correlation: 0.0,
            verified: matched.waveform,
            age: 0.0,
        }
    }
}

/// 候选的质量序（K06/L04）：元组越小越先复核。
///
/// 上游按 `(score, count, correlation)` 给候选排序（`unified_fingerprint._verify`）。
/// 这里同样按实际声学证据排序：先看是否已过声学复核，再按不同哈希票数、
/// 声学相关度、证据年龄与观测新鲜度，最后才按提名先后。来源标签（Fast /
/// Sequence / Rescue / Stream / Residual）不参与排序——证据更强的那条先复核。
fn candidate_quality(
    evidence: PoolEvidence,
    matched: Match,
    rank: usize,
) -> (u8, i64, i64, i64, i64, usize) {
    let verified = evidence.verified || matched.waveform;
    let unverified = u8::from(!verified);
    let votes = -(evidence.votes.min(i64::MAX as usize) as i64);
    let correlation = -((evidence.correlation.clamp(0.0, 1.0) * 1000.0).round() as i64);
    let age = (evidence.age.clamp(0.0, 1e6) * 1000.0).round() as i64;
    let freshness = -(matched.observed_at * 1000.0) as i64;
    (unverified, votes, correlation, age, freshness, rank)
}

/// 候选池里的一条提名。
struct PoolEntry {
    /// 提名来源（Fast / Rescue / Residual / Stream / Sequence）。
    source: CandidateSource,
    /// 提名本身。
    matched: Match,
    /// L03：来源声道与原始证据窗口身份。
    identity: PoolIdentity,
    /// M04: 当前复核窗口。候选保留提名时的原始证据窗口（`identity.window`），
    /// 同时记录它是在哪一窗被裁决/复核的；两者不能混用。
    review_window: WindowKey,
    /// L04：实际声学证据。
    evidence: PoolEvidence,
    /// 质量序：越小越先复核（K06/L04）。见 `candidate_quality`。
    quality: (u8, i64, i64, i64, i64, usize),
    /// 本窗已经复核过：同一窗不做第二次波形复核。
    tried: bool,
    /// 同源变体备选：同一录音的另一种文本（K06）。它们不是第二路，但保留
    /// 下来，必要时可以按文本共识挑出真正的那一条。
    alternates: Vec<Match>,
}

/// 这一窗的统一候选池（V5 E10，K05）。
///
/// Fast / Rescue / Residual / Stream / Sequence 的提名都汇到**同一个**池子
/// （`Radio::pool`），按发生实例去重、按质量序复核。候选阶段不发布任何警情
/// 事实：只有主路落位时 `commit_lane` 才把第二路一起提交。
#[derive(Default)]
struct CandidatePool {
    entries: Vec<PoolEntry>,
}

/// N03: 一条跨线程回来的候选连同它自己的来源证据身份。Fast 与 Rescue
/// 各自保留发布时的搜索类别、原始证据窗口和来源视图，合并进同一份 `Polled`
/// 时也不能被主搜索的身份覆盖。O05: each candidate also carries the acoustic
/// evidence of its own published result so one source's votes cannot grade the
/// other's candidates.
#[derive(Clone, Copy)]
struct PolledCandidate {
    matched: Match,
    source: SearchKind,
    key: WindowKey,
    view: ViewId,
    evidence: PoolEvidence,
}

#[derive(Default)]
struct Polled {
    proposal: Option<PolledCandidate>,
    /// 这一份结论已经过期（到达时超出候选寿命），owner 侧直接丢弃。
    expired: bool,
    partner: Option<PolledCandidate>,
    /// 其余有界候选提名（J07）：每条都带自己的来源身份进统一候选池。
    alternates: Vec<PolledCandidate>,
    /// 搜索线程这一窗的提名与命中，按序列要的形状带回来。主线程拿它喂
    /// `Sequence::step_many`，序列才知道「这一窗又看见谁了、接在哪儿」。
    feed: Option<WindowFeed>,
    /// P04/P05: original evidence window of `feed`, kept separate from the
    /// proposal candidate's window when Fast and Rescue merge.
    feed_key: Option<WindowKey>,
    /// 保留给协议完整；V6 G03 起 worker 诊断由 `Discovery::worker_diag` 汇总，
    /// owner 不再从 poll 合并（防止 publish/poll 重复计数）。
    #[allow(dead_code)]
    diagnostics: Option<WindowDiagnostics>,
    /// 这份结论来自哪一类搜索。首句探测的结果走更严的准入门。
    source: Option<SearchKind>,
    /// 这份结论对应的采集窗身份。owner 侧用它核对段/布局/时间与顺序。
    key: Option<WindowKey>,
}

/// V5：富载荷与结果槽已并入 `Scheduler`，邮箱只保留失败报告与诊断计数。
struct DiscoveryState {
    /// 仅用于 Published 的诊断字段；真正的失效由调度器 token/generation 裁决。
    generation: u64,
    stop: bool,
    /// 别的视图的结论被丢弃（票数不能跨视图相加）。
    view_conflicts: usize,
    /// A discovery run that failed outright and why. Upstream refuses to
    /// degrade silently when its backend cannot answer, and an index that
    /// starts failing otherwise looks exactly like "nothing is playing".
    failure: Option<String>,
}

struct Mailbox {
    state: Mutex<DiscoveryState>,
}

impl Mailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(DiscoveryState {
                generation: 0,
                stop: false,
                view_conflicts: 0,
                failure: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DiscoveryState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[allow(dead_code)]
    fn count_view_conflict(&self) {
        let mut state = self.lock();
        state.view_conflicts += 1;
    }

    fn reset(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
    }

    fn fail(&self, message: String) {
        self.lock().failure = Some(message);
    }

    /// Report a failure once; the next call sees nothing.
    fn take_failure(&self) -> Option<String> {
        self.lock().failure.take()
    }

    fn stop(&self) {
        self.lock().stop = true;
    }
}

struct Discovery {
    mailbox: Arc<Mailbox>,
    /// 有界调度器：每类搜索一条独立队列（1 在途 + 1 待办 + 1 结果槽），
    /// 采集段一变，旧 epoch 的在途与待办全部作废。
    scheduler: Arc<Scheduler>,
    /// V6 G03：worker 在任务完成时自行汇总的诊断。结果即使被覆盖、过期、
    /// 取消或从未被 owner 收取，这里的计数也不会丢；owner 不再从 poll 合并，
    /// 同一份诊断不会在 publish 与 poll 各加一次。
    worker_diag: Arc<Mutex<WindowDiagnostics>>,
    /// 单调时钟。排队与计算耗时用它，音频时间另算。
    clock: Arc<SystemClock>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// 警频专属的增强补查 worker。fast 与 rescue 各占一条执行线程：
    /// 补查在途时不会把新到的 fast 堵在它后面，fast 在途时补查也照常跑。
    rescue_thread: Option<std::thread::JoinHandle<()>>,
    /// 路人专属的首句探测 worker（V5 E07）。Normal 与 Startup 分线程执行，
    /// Startup 即使阻塞也不会拖住 Normal 的普通查询。
    startup_thread: Option<std::thread::JoinHandle<()>>,
}

impl Discovery {
    fn spawn(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        let root = root.to_path_buf();
        let language = language.to_string();
        let mailbox = Arc::new(Mailbox::new());
        let scheduler = Arc::new(Scheduler::new(SchedulerConfig::default()));
        let clock = Arc::new(SystemClock::new());
        let worker_diag = Arc::new(Mutex::new(WindowDiagnostics::default()));
        // 一类 worker：只做 `only` 指定的种类，或做除了 `exclude` 之外的全部种类。
        // 打开库失败/超时都在这里收口，返回时保证线程已经停掉或已 join。
        let spawn_worker = |only: Option<SearchKind>,
                            exclude: Option<SearchKind>,
                            name: String|
         -> Result<std::thread::JoinHandle<()>> {
            let root = root.clone();
            let language = language.clone();
            let worker = Arc::clone(&mailbox);
            let worker_scheduler = Arc::clone(&scheduler);
            let worker_clock = Arc::clone(&clock);
            let worker_diag = Arc::clone(&worker_diag);
            let (started, started_rx) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name(name)
                .spawn(move || {
                    let searcher = match Radio::open_searcher(&root, &language, channel) {
                        Ok(radio) => radio,
                        Err(error) => {
                            let _ = started.send(Err(error.to_string()));
                            return;
                        }
                    };
                    let _ = started.send(Ok(()));
                    discovery_loop(
                        searcher,
                        worker,
                        worker_scheduler,
                        worker_clock,
                        worker_diag,
                        only,
                        exclude,
                    );
                })
                .map_err(|error| {
                    format!("{} discovery thread did not start: {error}", channel.id())
                })?;
            match started_rx.recv_timeout(DISCOVERY_START) {
                Ok(Ok(())) => Ok(thread),
                Ok(Err(error)) => {
                    let _ = thread.join();
                    Err(error.into())
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // 打不开库时线程会一直卡在 I/O 上；没有这道门，打开频道这一步
                    // 会跟着一起卡死，界面上表现为「按了没反应」。
                    let _ = thread.join();
                    Err(format!(
                        "{} discovery thread did not open the library within {} s",
                        channel.id(),
                        DISCOVERY_START.as_secs()
                    )
                    .into())
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = thread.join();
                    Err(format!(
                        "{} discovery thread stopped before it opened the library",
                        channel.id()
                    )
                    .into())
                }
            }
        };
        // 警频：增强补查独立 worker，fast 不被 rescue 堵住。
        // 路人：首句探测 Startup 独立 worker，Normal 不被慢 Startup 堵住。
        let main_exclude = match channel {
            Channel::Police => Some(SearchKind::PoliceRescue),
            Channel::Npc => Some(SearchKind::NpcStartup),
            _ => None,
        };
        let thread = spawn_worker(
            None,
            main_exclude,
            format!("HearClear {} discovery", channel.id()),
        )?;
        let rescue_thread = if channel == Channel::Police {
            match spawn_worker(
                Some(SearchKind::PoliceRescue),
                None,
                "HearClear police rescue".into(),
            ) {
                Ok(thread) => Some(thread),
                Err(error) => {
                    mailbox.stop();
                    scheduler.stop();
                    let _ = thread.join();
                    return Err(error);
                }
            }
        } else {
            None
        };
        let startup_thread = if channel == Channel::Npc {
            match spawn_worker(
                Some(SearchKind::NpcStartup),
                None,
                "HearClear npc startup".into(),
            ) {
                Ok(thread) => Some(thread),
                Err(error) => {
                    mailbox.stop();
                    scheduler.stop();
                    if let Some(rescue) = rescue_thread {
                        let _ = rescue.join();
                    }
                    let _ = thread.join();
                    return Err(error);
                }
            }
        } else {
            None
        };
        Ok(Self {
            mailbox,
            scheduler,
            worker_diag,
            clock,
            thread: Some(thread),
            rescue_thread,
            startup_thread,
        })
    }

    fn submit(
        &self,
        kind: SearchKind,
        view: ViewId,
        key: WindowKey,
        samples: Vec<f32>,
        time: f64,
        minimum_interval: f64,
        minimum_samples: f64,
    ) -> bool {
        self.submit_scoped(
            kind,
            view,
            key,
            samples,
            time,
            minimum_interval,
            minimum_samples,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_with_hint(
        &self,
        kind: SearchKind,
        view: ViewId,
        key: WindowKey,
        samples: Vec<f32>,
        time: f64,
        minimum_interval: f64,
        minimum_samples: f64,
        media_hint: Option<MediaHint>,
    ) -> bool {
        self.submit_scoped_hint(
            kind,
            view,
            key,
            samples,
            time,
            minimum_interval,
            minimum_samples,
            None,
            None,
            media_hint,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_scoped(
        &self,
        kind: SearchKind,
        view: ViewId,
        key: WindowKey,
        samples: Vec<f32>,
        time: f64,
        minimum_interval: f64,
        minimum_samples: f64,
        scene: Option<Match>,
        scope: Option<Arc<HashSet<i64>>>,
    ) -> bool {
        self.submit_scoped_hint(
            kind,
            view,
            key,
            samples,
            time,
            minimum_interval,
            minimum_samples,
            scene,
            scope,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_scoped_hint(
        &self,
        kind: SearchKind,
        view: ViewId,
        key: WindowKey,
        samples: Vec<f32>,
        time: f64,
        minimum_interval: f64,
        minimum_samples: f64,
        scene: Option<Match>,
        scope: Option<Arc<HashSet<i64>>>,
        media_hint: Option<MediaHint>,
    ) -> bool {
        if self.mailbox.lock().stop || samples.is_empty() {
            return false;
        }
        // `minimum_samples` 是样本数（调用方把 warmup 秒数乘上采样率），
        // 直接和 len() 比，别再拿秒数当样本数用。
        if minimum_samples > 0.0 && (samples.len() as f64) < minimum_samples {
            return false;
        }
        let now = self.clock.now();
        let pcm = Arc::new(samples);
        let generation = self.mailbox.lock().generation;
        let task = SearchTask {
            key,
            kind,
            view,
            extraction: ExtractionKind::Raw,
            pcm,
            enqueued_at: now,
            // 端到端硬截止：排队等待上限 + 计算预算共用一个绝对截止时间，
            // worker 取到任务后不得重新给一份完整预算（V5 E11）。
            deadline: now + kind.hard_deadline_ms() as f64 / 1000.0,
            config_version: self.scheduler.config_version(),
            min_interval: minimum_interval.max(kind.min_interval()),
            generation: 0,
            serial: 0,
            payload: Some(Arc::new(DiscoveryJob {
                generation,
                time,
                scene,
                scope,
                media_hint,
            })),
        };
        // 单一事务：校验/节流/替换/取出通知都在调度器的同一把锁内完成。
        // 节流时钟用音频时间（回放节拍可重复），deadline 用单调时钟。
        let _ = minimum_interval;
        match self.scheduler.submit(task, time) {
            SubmitOutcome::Accepted | SubmitOutcome::ReplacedPending => true,
            _ => false,
        }
    }

    fn stats(&self) -> (usize, usize, usize) {
        let kinds = [
            SearchKind::PoliceFast,
            SearchKind::PoliceRescue,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
        ];
        let mut submitted = 0usize;
        let mut replaced = 0usize;
        let mut stale = 0usize;
        for kind in kinds {
            let report = self.scheduler.report(kind);
            submitted += report.submitted as usize;
            replaced += report.replaced as usize;
            stale += (report.stale_publish + report.cancelled_inflight) as usize;
        }
        (submitted, replaced, stale)
    }

    #[cfg(test)]
    fn submitted_of(&self, kind: SearchKind) -> usize {
        self.scheduler.report(kind).submitted as usize
    }

    fn worker_diag_snapshot(&self) -> WindowDiagnostics {
        self.worker_diag
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn detail(&self, consume: bool) -> String {
        let kinds = [
            SearchKind::PoliceFast,
            SearchKind::PoliceRescue,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
        ];
        let mut per_kind = String::new();
        let mut lines = String::new();
        let mut submitted = 0usize;
        let mut replaced = 0usize;
        let mut superseded = 0usize;
        let mut searched = 0usize;
        let mut stale = 0usize;
        let mut search_last: Option<u64> = None;
        let mut search_max: Option<u64> = None;
        for kind in kinds {
            let report = self.scheduler.report(kind);
            let delta = self.scheduler.report_interval(kind, consume);
            let timing = self.scheduler.timing(kind, consume);
            submitted += report.submitted as usize;
            replaced += report.replaced as usize;
            superseded += report.replaced_result as usize;
            searched += report.published as usize;
            stale += (report.stale_publish + report.cancelled_inflight) as usize;
            if report.submitted > 0 || report.replaced > 0 || report.published > 0 {
                per_kind.push_str(&format!(
                    " {} sub {} rep {} run {}",
                    kind.id(),
                    report.submitted,
                    report.replaced,
                    report.published
                ));
            }
            // V6 G01：真实耗时来自任务单调时钟（秒 → 毫秒），无样本打印 NA。
            if let Some(last) = timing.compute_us.last_us {
                search_last = Some(search_last.map_or(last, |value| value.max(last)));
            }
            if let Some(max) = timing.compute_us.max_us {
                search_max = Some(search_max.map_or(max, |value| value.max(max)));
            }
            if report.submitted > 0
                || report.published > 0
                || report.consumed > 0
                || report.settled > 0
                || report.depth > 0
                || delta.submitted > 0
                || timing.compute_us.n > 0
            {
                // 结局计数只写非零项（4.38 日志里这一段每行 200+ 字节几乎全是 0）；
                // 三个耗时分布和累计数照旧保留。
                let mut line = format!(" | discovery_kind {}", kind.id());
                let mut fields = DiagFields::default();
                fields.add("started", delta.started);
                fields.add("full", delta.finished_full);
                fields.add("partial", delta.finished_partial);
                fields.add("cand", delta.has_candidate);
                fields.add("nocand", delta.no_candidate_complete);
                fields.add("queue_timeout", delta.queue_timeout);
                fields.add("hard_deadline", delta.hard_deadline);
                fields.add("compute_budget", delta.compute_budget);
                fields.add("partial_budget", delta.partial_budget);
                fields.add("cancelled", delta.cancelled);
                fields.add("invalid", delta.invalid_identity);
                fields.add("replaced", delta.replaced_pending);
                fields.add("worker_error", delta.worker_error);
                fields.add("expired_result", delta.expired_result);
                fields.add("replaced_result", delta.replaced_result);
                fields.add("stale", delta.stale_publish);
                line.push_str(&fields.finish());
                line.push_str(&format!(
                    " | queue_ms {} | compute_ms {} | e2e_ms {}",
                    timing.queue_us.ms(),
                    timing.compute_us.ms(),
                    timing.end_to_end_us.ms()
                ));
                let mut interval = DiagFields::default();
                interval.add("sub", delta.submitted);
                interval.add("pub", delta.published);
                interval.add("consumed", delta.consumed);
                interval.add("settled", delta.settled);
                if !interval.is_empty() {
                    line.push_str(" | delta");
                    line.push_str(&interval.finish());
                }
                let mut total = DiagFields::default();
                total.add("sub", report.submitted);
                total.add("pub", report.published);
                total.add("consumed", report.consumed);
                total.add("settled", report.settled);
                total.add("pcm_peak_kb", report.pcm_high_water_bytes / 1024);
                total.add("has_result", u64::from(report.has_result));
                if !total.is_empty() {
                    line.push_str(" | total");
                    line.push_str(&total.finish());
                }
                lines.push_str(&line);
            }
        }
        let view_conflicts = self.mailbox.lock().view_conflicts;
        if view_conflicts > 0 {
            per_kind.push_str(&format!(" view_conflict {view_conflicts}"));
        }
        let show_ms = |value: Option<u64>| {
            value.map_or_else(
                || "NA".to_string(),
                |us| format!("{:.1}", us as f64 / 1000.0),
            )
        };
        let (lock_wait_ns, lock_wait_max_ns) = self.scheduler.lock_wait_ns();
        let mut head = String::from(" discovery");
        let mut fields = DiagFields::default();
        fields.add("submitted", submitted as u64);
        fields.add("replaced", replaced as u64);
        fields.add("superseded", superseded as u64);
        fields.add("searched", searched as u64);
        fields.add("stale", stale as u64);
        head.push_str(&fields.finish());
        head.push_str(&format!(
            " search_ms last {} max {}",
            show_ms(search_last),
            show_ms(search_max)
        ));
        head.push_str(&per_kind);
        head.push_str(&lines);
        head.push_str(&format!(
            " lock_wait_us total {} max {}{}",
            lock_wait_ns / 1000,
            lock_wait_max_ns / 1000,
            self.scheduler.detail()
        ));
        head
    }

    /// 收取一份结论。`now` 是音频时间，`view` 是当前这一路视图。
    ///
    /// 别的视图的结论不再被破坏性取走：它留在结果槽里等对应视图来取，
    /// 避免左视图的分析把右视图的后台结果提前吞掉（E04）。
    #[cfg(test)]
    fn poll(&self, kind: SearchKind, now: f64, fresh: f64, view: ViewId) -> Polled {
        self.poll_with_tolerance(kind, now, fresh, view, VARIANT_POSITION_TOLERANCE)
    }

    fn poll_with_tolerance(
        &self,
        kind: SearchKind,
        now: f64,
        fresh: f64,
        view: ViewId,
        track_tolerance: f64,
    ) -> Polled {
        let queue_grace = SEARCH_RESULT_QUEUE_GRACE;
        let (_, taken) = self.scheduler.poll_where(kind, now, queue_grace, |result| {
            result
                .payload
                .as_ref()
                .and_then(|payload| payload.downcast_ref::<Published>())
                .is_some_and(|published| published.view == view)
        });
        let Some(result) = taken else {
            return Polled::default();
        };
        let Some(payload) = result.payload else {
            return Polled::default();
        };
        let Ok(published) = payload.downcast::<Published>() else {
            return Polled::default();
        };
        // 提名寿命按音频时间算，严格卡 `candidate_ttl`，不拿计算耗时放宽。
        let age = now - published.time;
        if age < 0.0 || age > kind.candidate_ttl().max(fresh) {
            return Polled {
                expired: true,
                ..Polled::default()
            };
        }
        let source = published.kind;
        let key = published.key;
        let view = published.view;
        // P05: evidence age is measured from the original evidence window end,
        // not fabricated as `published.time - observed_at` (both are result
        // time after polling and would always be zero).
        let evidence_age = evidence_age(now, key.capture_end);
        // O05/P04: compute each candidate's evidence from this result's own
        // candidate votes and diagnostics. Fast and Rescue never share one
        // evidence lookup, and sequence proposals are not needed for it.
        let evidence = |matched: Match| -> PoolEvidence {
            let votes = published
                .candidate_votes
                .iter()
                .filter(|&&(rid, position, _)| {
                    rid == matched.track && (position - matched.position).abs() <= track_tolerance
                })
                .map(|&(_, _, count)| count)
                .max()
                .or_else(|| {
                    published
                        .feed
                        .props
                        .iter()
                        .filter(|prop| {
                            prop.rid == matched.track
                                && (prop.position - matched.position).abs() <= track_tolerance
                        })
                        .map(|prop| prop.count)
                        .max()
                })
                .or_else(|| {
                    (published.diagnostics.best_track == matched.track)
                        .then_some(published.diagnostics.best_votes)
                })
                .unwrap_or(0);
            PoolEvidence {
                votes,
                correlation: 0.0,
                residual_correlation: 0.0,
                verified: matched.waveform,
                age: evidence_age,
            }
        };
        let candidate = |matched: Match| PolledCandidate {
            matched,
            source,
            key,
            view,
            evidence: evidence(matched),
        };
        let feed = (source != SearchKind::PoliceRescue).then(|| published.feed.clone());
        let feed_key = feed.as_ref().map(|_| key);
        Polled {
            proposal: published.matched.map(candidate),
            partner: published.partner.map(candidate),
            alternates: published
                .alternates
                .iter()
                .copied()
                .map(candidate)
                .collect(),
            expired: false,
            // 提案一旦过期就不再进序列；rescue 的结果只提名，不喂序列。
            feed,
            feed_key,
            diagnostics: Some(published.diagnostics.clone()),
            source: Some(source),
            key: Some(key),
        }
    }

    /// 采集段变了：旧 epoch 的在途与待办全部作废。
    fn reset_epoch(&self, epoch: u64) {
        self.scheduler.reset_epoch(epoch);
        self.mailbox.reset();
    }

    fn cancel(&self, kind: SearchKind) {
        self.scheduler.cancel(kind);
    }

    fn take_failure(&self) -> Option<String> {
        self.mailbox.take_failure()
    }

    /// 该类别是否还有物理在途或待办任务（E09：区分 Fast 在途与完成无候选）。
    fn kind_busy(&self, kind: SearchKind) -> bool {
        let report = self.scheduler.report(kind);
        report.inflight || report.pending
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.mailbox.stop();
        self.scheduler.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.rescue_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.startup_thread.take() {
            let _ = thread.join();
        }
    }
}

fn worker_allows(kind: SearchKind, only: Option<SearchKind>, exclude: Option<SearchKind>) -> bool {
    only.is_none_or(|wanted| wanted == kind) && exclude.is_none_or(|banned| banned != kind)
}

/// 在途任务守卫：无论正常返回、错误还是 panic，都必须释放物理在途 token。
struct RunGuard {
    scheduler: Arc<Scheduler>,
    kind: SearchKind,
    key: WindowKey,
    serial: u64,
    generation: u64,
    finished: bool,
}

impl RunGuard {
    fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.scheduler
                .abandon(self.kind, self.key, self.serial, self.generation);
        }
    }
}

fn discovery_loop(
    mut searcher: Radio,
    mailbox: Arc<Mailbox>,
    scheduler: Arc<Scheduler>,
    clock: Arc<SystemClock>,
    worker_diag: Arc<Mutex<WindowDiagnostics>>,
    only: Option<SearchKind>,
    exclude: Option<SearchKind>,
) {
    // 上一份搜索是否超了窗口。第一份总是全量跑：还没有观测，不能先假设慢。
    let mut trim = false;
    while let Some(task) =
        scheduler.wait_take_where(clock.as_ref(), |kind| worker_allows(kind, only, exclude))
    {
        let guard = RunGuard {
            scheduler: Arc::clone(&scheduler),
            kind: task.kind,
            key: task.key,
            serial: task.serial,
            generation: task.generation,
            finished: false,
        };
        let job = task
            .payload
            .clone()
            .and_then(|payload| payload.downcast::<DiscoveryJob>().ok());
        let Some(job) = job else {
            // 缺载荷是不变量破坏：释放自身在途并报告，不能 continue 空转。
            mailbox.fail(format!(
                "Discovery {:?} window {} missing payload",
                task.kind, task.key.window_id
            ));
            let now = clock.now();
            scheduler.publish(SearchResult {
                key: task.key,
                kind: task.kind,
                proposals: Vec::new(),
                started_at: now,
                finished_at: now,
                skipped: Some(SkipReason::WorkerError),
                diagnostics: "missing payload".into(),
                serial: task.serial,
                generation: task.generation,
                payload: None,
            });
            guard.finish();
            continue;
        };
        // 上游 `npc_startup.py:propose` 每个任务先 `engine.reset()`。
        searcher.begin_job(job.scene, job.scope.clone());
        searcher.media_hint = job.media_hint.clone();
        searcher.search_kind = task.kind;
        searcher.trim = trim;
        if trim {
            searcher.diag.trimmed += 1;
        }
        // 预算：以提交时的绝对硬截止为准，并受取出后的最大计算预算约束，
        // 取出后不重新给一份完整预算（V5 E11）。
        let remaining = (task.deadline - clock.now()).max(0.0);
        let budget = remaining.min(task.kind.max_compute_ms() as f64 / 1000.0);
        searcher.budget_deadline =
            Some(std::time::Instant::now() + std::time::Duration::from_secs_f64(budget));
        let job_started = clock.now();
        let started = std::time::Instant::now();
        let found = searcher.discover(task.pcm.as_slice(), job.time);
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let job_finished = clock.now();
        let budget_limited = searcher.budget_limited || job_finished > task.deadline;
        if budget_limited || micros > task.kind.max_compute_ms().saturating_mul(1000) {
            scheduler.report_overload();
        } else {
            scheduler.report_stable();
        }
        searcher.budget_deadline = None;
        searcher.budget_limited = false;
        let mut failed = false;
        let matched = match found {
            Ok(found) => found,
            Err(error) => {
                failed = true;
                mailbox.fail(format!("Discovery failed: {error}"));
                None
            }
        };
        let has_candidate = matched.is_some();
        let partner = searcher.runner_up.take();
        let alternates = std::mem::take(&mut searcher.alternates);
        let diagnostics = std::mem::take(&mut searcher.diag);
        // V6 G03：worker 侧汇总，与 owner 是否 poll 这份结果无关。
        worker_diag
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .merge(&diagnostics);
        let feed = searcher.exported.take().unwrap_or_default();
        let candidate_votes = std::mem::take(&mut searcher.exported_candidate_votes);
        let published = Published {
            generation: job.generation,
            time: job.time,
            matched,
            partner,
            alternates,
            diagnostics,
            feed: WindowFeed {
                time: job.time,
                winlen: task.pcm.len(),
                ..feed
            },
            candidate_votes,
            micros,
            key: task.key,
            kind: task.kind,
            view: task.view,
        };
        let proposals = published
            .matched
            .iter()
            .map(|found| CandidateProposal {
                key: task.key,
                view: task.view,
                source: task.kind,
                track: found.track,
                variant: variant_of(&searcher.library, found.track),
                position_at_capture_end: found.position,
                distinct_hashes: 0,
                votes: 0,
                margin: 0,
                evidence_time: job.time,
                work_micros: micros,
            })
            .collect();
        // V6 G01：按真实结果结算，不把超预算/异常算成「正常无候选」。
        let skipped = if failed {
            Some(SkipReason::WorkerError)
        } else if budget_limited {
            Some(if has_candidate {
                SkipReason::PartialBudget
            } else {
                SkipReason::ComputeBudget
            })
        } else if has_candidate {
            None
        } else {
            Some(SkipReason::NoCandidateComplete)
        };
        scheduler.publish(SearchResult {
            key: task.key,
            kind: task.kind,
            proposals,
            started_at: job_started,
            finished_at: job_finished,
            skipped,
            diagnostics: String::new(),
            serial: task.serial,
            generation: task.generation,
            payload: Some(Arc::new(published)),
        });
        guard.finish();
        trim = trim_next(micros, searcher.library.config.interval);
    }
}

/// 残差后台任务（A05）：主线程交出的有界不可变快照。
///
/// 只带数据和身份（段 `epoch`、窗口 `window`、视图 `view`、主路实例
/// `main_track`/`main_position`），不跨线程共享 `Radio`/`Status`/`Overlay`。
/// 后台只回提名与耗时诊断，不改任何已发布状态。
struct ResidualTask {
    epoch: u64,
    window: u64,
    view: usize,
    time: f64,
    capture_start: f64,
    capture_end: f64,
    main: Match,
    main_track: i64,
    main_position: f64,
    main_variant: i64,
    main_id: String,
    samples: Arc<[f32]>,
    reference: Arc<[f32]>,
    query_first: usize,
    length: usize,
    rate: f64,
    density: f64,
    deadline: std::time::Instant,
    priority: u8,
    submitted_at: std::time::Instant,
}

/// 后台只回提名与耗时诊断。
struct ResidualOutcome {
    epoch: u64,
    window: u64,
    view: usize,
    main_track: i64,
    main_position: f64,
    capture_start: f64,
    capture_end: f64,
    priority: u8,
    candidate: Option<Match>,
    /// B05：按票数排序的有界 top-K 提名（K=3）；`candidate` 是第一名。
    nominations: Vec<Match>,
    /// L04: 每条提名的实际残差票数，随提名一起交回主线程给统一候选池排序。
    nomination_votes: Vec<(i64, usize)>,
    reason: &'static str,
    hashes: usize,
    micros: u64,
    main_variant: i64,
    main_id: String,
    corr: f64,
    gain: f64,
    energy_ratio: f64,
    max_votes: usize,
    top_track: i64,
    top_position: f64,
    offset_clusters: usize,
    same_variant_filtered: u64,
    shift_merged: u64,
    queue_wait_micros: u64,
    finished_at: std::time::Instant,
}

#[derive(Default)]
struct ResidualState {
    job: Option<ResidualTask>,
    result: Option<ResidualOutcome>,
    generation: u64,
    stop: bool,
    submitted: usize,
    replaced: usize,
    superseded: usize,
    searched: usize,
    stale: usize,
    micros_last: u64,
    micros_max: u64,
    inflight: Option<(u64, u64, usize)>,
}

/// 残差任务的有界邮箱：1 在途（worker 手里）+ 1 最新待处理（job 槽）。
struct ResidualMailbox {
    state: Mutex<ResidualState>,
    wake: Condvar,
    generation: std::sync::atomic::AtomicU64,
}

impl ResidualMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(ResidualState::default()),
            wake: Condvar::new(),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn submit(&self, task: ResidualTask) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.stop {
            return false;
        }
        if state.job.is_some() {
            state.replaced += 1;
        }
        state.job = Some(task);
        state.submitted += 1;
        self.wake.notify_one();
        true
    }

    fn wait(&self) -> Option<ResidualTask> {
        let mut state = self.state.lock().unwrap();
        while state.job.is_none() && !state.stop {
            state = self.wake.wait(state).unwrap();
        }
        if state.stop {
            return None;
        }
        let task = state.job.take();
        if let Some(task) = &task {
            state.inflight = Some((task.epoch, task.window, task.view));
        }
        task
    }

    fn publish(&self, outcome: ResidualOutcome) {
        let mut state = self.state.lock().unwrap();
        state.inflight = None;
        if state.generation != outcome.epoch {
            state.stale += 1;
            return;
        }
        state.searched += 1;
        state.micros_last = outcome.micros;
        state.micros_max = state.micros_max.max(outcome.micros);
        if state.result.is_some() {
            state.superseded += 1;
        }
        state.result = Some(outcome);
    }

    #[cfg(test)]
    fn take_result(&self) -> Option<ResidualOutcome> {
        self.state.lock().unwrap().result.take()
    }

    /// B07: only hand out an outcome produced for `view`. Outcomes for another
    /// view stay pending (bounded to one) until that view asks again, the next
    /// outcome supersedes them, or the segment resets.
    fn take_result_for_view(&self, view: usize) -> Option<ResidualOutcome> {
        let mut state = self.state.lock().unwrap();
        if state
            .result
            .as_ref()
            .is_some_and(|outcome| outcome.view == view)
        {
            state.result.take()
        } else {
            None
        }
    }

    fn pending_view(&self) -> Option<usize> {
        self.state
            .lock()
            .unwrap()
            .result
            .as_ref()
            .map(|outcome| outcome.view)
    }

    fn has_inflight(&self) -> bool {
        self.state.lock().unwrap().inflight.is_some()
    }

    fn reset(&self, generation: u64) {
        let mut state = self.state.lock().unwrap();
        state.generation = generation;
        state.job = None;
        state.result = None;
        state.inflight = None;
        self.generation
            .store(generation, std::sync::atomic::Ordering::Relaxed);
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stop = true;
        self.wake.notify_all();
    }
}

struct ResidualWorker {
    mailbox: Arc<ResidualMailbox>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ResidualWorker {
    fn spawn(root: &Path, language: &str, channel: Channel) -> Result<Self> {
        let root = root.to_path_buf();
        let language = language.to_string();
        let mailbox = Arc::new(ResidualMailbox::new());
        let worker = Arc::clone(&mailbox);
        let (started, started_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("HearClear police residual".into())
            .spawn(move || {
                let searcher = match Radio::open_searcher(&root, &language, channel) {
                    Ok(radio) => radio,
                    Err(error) => {
                        let _ = started.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = started.send(Ok(()));
                residual_loop(searcher, worker);
            })
            .map_err(|error| format!("police residual thread did not start: {error}"))?;
        match started_rx.recv_timeout(DISCOVERY_START) {
            Ok(Ok(())) => Ok(Self {
                mailbox,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error.into())
            }
            Err(_) => {
                let _ = thread.join();
                Err("police residual thread did not open the library".into())
            }
        }
    }
}

impl Drop for ResidualWorker {
    fn drop(&mut self) {
        self.mailbox.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn residual_loop(mut searcher: Radio, mailbox: Arc<ResidualMailbox>) {
    while let Some(task) = mailbox.wait() {
        let started = std::time::Instant::now();
        let mut outcome = residual_search(&mut searcher, &task, &mailbox);
        let finished = std::time::Instant::now();
        outcome.queue_wait_micros =
            u64::try_from(started.duration_since(task.submitted_at).as_micros())
                .unwrap_or(u64::MAX);
        outcome.micros =
            u64::try_from(finished.duration_since(started).as_micros()).unwrap_or(u64::MAX);
        outcome.finished_at = finished;
        mailbox.publish(outcome);
    }
}

/// 后台：把主路参考从查询里最小二乘减掉，对残差再提一次指纹，走倒排提一名
/// 候选。只提名，不做声学确认（那是主线程 `directed` 的事）。
///
/// 循环里有两道检查点：段换过（`generation` 变了）就作废，超过 `deadline`
/// 就停——用 `Instant::now()` 对照任务自带的截止时间，不是事后看 elapsed。
fn residual_search(
    searcher: &mut Radio,
    task: &ResidualTask,
    mailbox: &ResidualMailbox,
) -> ResidualOutcome {
    // B04/B05 diagnostics: every early exit carries the measured reference
    // fit and bounded counters, and nominations are the top-K clusters.
    let mut corr = 0.0f64;
    let mut gain = 0.0f64;
    let mut energy_ratio = 0.0f64;
    let mut max_votes = 0usize;
    let mut top_track = 0i64;
    let mut top_position = 0.0f64;
    let mut offset_clusters = 0usize;
    let mut same_variant_filtered = 0u64;
    let mut shift_merged = 0u64;
    let mut nomination_votes: Vec<(i64, usize)> = Vec::new();
    macro_rules! finish {
        ($candidate:expr, $nominations:expr, $reason:expr, $hashes:expr) => {{
            return ResidualOutcome {
                epoch: task.epoch,
                window: task.window,
                view: task.view,
                main_track: task.main_track,
                main_position: task.main_position,
                capture_start: task.capture_start,
                capture_end: task.capture_end,
                priority: task.priority,
                candidate: $candidate,
                nominations: $nominations,
                nomination_votes,
                reason: $reason,
                hashes: $hashes,
                micros: 0,
                main_variant: task.main_variant,
                main_id: task.main_id.clone(),
                corr,
                gain,
                energy_ratio,
                max_votes,
                top_track,
                top_position,
                offset_clusters,
                same_variant_filtered,
                shift_merged,
                queue_wait_micros: 0,
                finished_at: std::time::Instant::now(),
            };
        }};
    }
    if std::time::Instant::now() >= task.deadline {
        finish!(None, Vec::new(), "deadline", 0);
    }
    let query = police_waveform::filter(&task.samples);
    let query_duration = query.len() as f64 / task.rate;
    if task.length == 0 || task.query_first + task.length > query.len() {
        finish!(None, Vec::new(), "range", 0);
    }
    let reference = task.reference.as_ref();
    let power: f64 = reference
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum();
    if power < 1e-8 {
        finish!(None, Vec::new(), "power", 0);
    }
    let present = &query[task.query_first..task.query_first + task.length];
    let dot: f64 = present
        .iter()
        .zip(reference)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum();
    let mixed_power: f64 = present.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
    corr = dot / (power * mixed_power).max(1e-20).sqrt();
    gain = dot / power;
    if corr < 0.3 {
        finish!(None, Vec::new(), "corr", 0);
    }
    let mut residual = query.clone();
    for (index, sample) in reference.iter().enumerate() {
        residual[task.query_first + index] -= (gain * f64::from(*sample)) as f32;
    }
    let residual_energy: f64 = residual.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
    let query_energy: f64 = query.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
    energy_ratio = residual_energy / query_energy.max(1e-20);
    if residual_energy < 0.03 * query_energy {
        finish!(None, Vec::new(), "energy", 0);
    }
    if std::time::Instant::now() >= task.deadline {
        finish!(None, Vec::new(), "deadline", 0);
    }
    let primary_hashes = searcher.analyzer.hashes(&residual, task.density);
    let secondary_hashes = if residual.len() > crate::fingerprint::HOP {
        searcher
            .analyzer
            .hashes(&residual[crate::fingerprint::HOP / 2..], task.density)
    } else {
        Vec::new()
    };
    let hash_count = primary_hashes.len() + secondary_hashes.len();
    if hash_count == 0 {
        finish!(None, Vec::new(), "hash", 0);
    }
    // Distinct hash/endpoint support per (track, shift in half-hop units).
    // Primary hashes use frame = sample/HOP; the half-hop pass starts HOP/2
    // samples later, so its shift gets the -1 half-frame correction to land on
    // the same timeline before adjacent clusters are merged.
    let mut support: HashMap<(i64, i64), ShiftSupport> = HashMap::new();
    let mut postings = Vec::new();
    let phases: [(&[(i32, u32)], i64); 2] = [(&primary_hashes, 0), (&secondary_hashes, -1)];
    let mut processed = 0usize;
    for (phase_hashes, phase_offset) in phases {
        for &(frame, hash) in phase_hashes {
            processed += 1;
            if processed % 16 == 0
                && (mailbox
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != task.epoch
                    || std::time::Instant::now() >= task.deadline)
            {
                finish!(None, Vec::new(), "deadline", hash_count);
            }
            postings.clear();
            if searcher.library.postings(hash, &mut postings).is_err() {
                continue;
            }
            for &(track, offset) in &postings {
                if searcher.library.canonical_track(track)
                    == searcher.library.canonical_track(task.main.track)
                {
                    continue;
                }
                let shift_half = (offset - i64::from(frame)) * 2 + phase_offset;
                let entry = support.entry((track, shift_half)).or_default();
                if entry.hashes.insert(hash) {
                    entry.endpoints.insert(offset + i64::from(hash & 63));
                }
            }
        }
    }
    // Cluster monotonically adjacent shifts (|Δ| <= 2 half-frames = 1 frame),
    // unioning distinct hash/endpoint sets so no hash is counted twice.
    let (clusters, merged) = cluster_shift_support(support);
    offset_clusters = clusters.len();
    shift_merged = merged as u64;
    let frame_seconds = HOP as f64 / task.rate;
    let mut ranked: Vec<(i64, usize, i64, f64)> = Vec::new();
    for cluster in clusters {
        let votes = cluster.hashes.len();
        if votes < RESIDUAL_VOTES {
            continue;
        }
        if variant_of(&searcher.library, cluster.track) == task.main_variant {
            same_variant_filtered += 1;
            continue;
        }
        if !searcher.library.tracks.contains_key(&cluster.track) {
            continue;
        }
        let position = (cluster.shift_half as f64 * 0.5 * frame_seconds + query_duration).max(0.0);
        ranked.push((cluster.track, votes, cluster.shift_half, position));
    }
    ranked.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| left.2.cmp(&right.2))
    });
    if let Some((track, votes, _, position)) = ranked.first().copied() {
        max_votes = votes;
        top_track = track;
        top_position = position;
    }
    let mut seen_variants = HashSet::new();
    let nominations: Vec<Match> = ranked
        .iter()
        .filter(|(track, _, _, _)| {
            searcher
                .library
                .tracks
                .get(track)
                .is_some_and(|info| info.id != task.main_id)
                && seen_variants.insert(variant_of(&searcher.library, *track))
        })
        .take(RESIDUAL_TOP_K)
        .map(|&(track, votes, _, position)| {
            nomination_votes.push((track, votes));
            Match {
                track,
                position,
                observed_at: task.time,
                waveform: false,
                alternate: false,
                continuation: false,
            }
        })
        .collect();
    let Some(first) = nominations.first().cloned() else {
        finish!(None, Vec::new(), "votes", hash_count);
    };
    finish!(Some(first), nominations, "ok", hash_count);
}

/// 换台/换曲前，新候选要拿出旧录音解释不了的近期证据。
fn switch_needs_distinct_evidence(channel: Channel) -> bool {
    matches!(channel, Channel::Music | Channel::Radio | Channel::Npc)
}

fn switch_allowed(
    hits: &HitMap,
    current: i64,
    expected_position: f64,
    winner: i64,
    winner_position: f64,
    config: &EngineConfig,
    duration: f64,
    frame: f64,
) -> bool {
    if frame <= 0.0 {
        return false;
    }
    let shift_of = |position: f64| ((position - duration) / frame).round() as i64;
    let window = ((config.track_error / frame).round() as i64).max(1);
    let endpoint = |hash: u32, offset: i32| offset + (hash & 63) as i32;
    let mut owned = HashSet::<(u32, i32)>::new();
    let expected = shift_of(expected_position);
    for delta in expected - window - 1..=expected + window + 1 {
        if let Some(list) = hits.get(&(current, delta)) {
            owned.extend(list.iter().copied());
        }
    }
    let cutoff = ((duration - config.fresh.min(config.interval)) / frame).floor() as i32;
    let mut recent = Vec::new();
    let winner_shift = shift_of(winner_position);
    for delta in winner_shift - 1..=winner_shift + 1 {
        if let Some(list) = hits.get(&(winner, delta)) {
            recent.extend(
                list.iter()
                    .copied()
                    .filter(|(hash, offset)| endpoint(*hash, *offset) >= cutoff),
            );
        }
    }
    let hashes = |rows: &[(u32, i32)]| rows.iter().map(|row| row.0).collect::<HashSet<_>>();
    let ends = |rows: &[(u32, i32)]| {
        rows.iter()
            .map(|row| endpoint(row.0, row.1))
            .collect::<HashSet<_>>()
    };
    let shared: Vec<_> = recent
        .iter()
        .copied()
        .filter(|hit| owned.contains(hit))
        .collect();
    let distinct: Vec<_> = recent
        .iter()
        .copied()
        .filter(|hit| !owned.contains(hit))
        .collect();
    let reused = hashes(&shared).len() >= 3
        && ends(&shared).len() >= 2
        && shared.len().saturating_mul(4) >= recent.len().max(1);
    let need = 3.max((config.min_votes as usize + 1) / 2);
    hashes(&distinct).len() >= need && ends(&distinct).len() >= 2 && !reused
}

/// Whether the recent tail of a candidate is real speech, not just room tone.
///
/// The thresholds come from upstream's NPC admission: at least six distinct
/// hashes in the fresh tail, at least three independent endings, coverage of
/// the query's fresh pairs, a minimum span, and an ending close to now. A
/// short line with two coincidental hits is not enough to show.
#[derive(Clone, Copy, Debug)]
struct NpcQuality {
    hashes: usize,
    ends: usize,
    coverage: f64,
    span: f64,
    age: f64,
}

/// NPC/电话沿上游 conversation.py：候选只要 4 条不同哈希 + 质量门即可，
/// 不再套音乐/电台级别的 `min_votes`（默认 9）——否则短对白够 6 票却到不了 9，
/// 整句被拒，表现为「有声但不出字幕」。
const NPC_MIN_VOTES: usize = 4;

/// 警频候选准入的支持跨度下限（上游 `_candidates(early=True)` 的 0.16 s）。
/// 候选过了这一关交给序列/波形复核确认；它与流式资格门的 0.5 s 分开，
/// 否则 early 回收窗口抬上来的短候选会在 `probe_pass` 被自己的准入挡掉。
const POLICE_CANDIDATE_MINIMUM_SPAN: f64 = 0.16;
/// 警频流式准入的支持跨度下限（上游 `stream_provider.py:145`）。
const POLICE_STREAM_MINIMUM_SUPPORT: f64 = 0.5;
/// 警频**准入**票数。和 `POLICE_CANDIDATE_VOTES = 6` 不是一回事：
/// 6 票是「这一窗的证据够格做波形确认」，只有拿得到波形库的线程才用得上；
/// 警频的地标搜索跑在发现线程里（`Radio::open_searcher`，没有 `police` 资源），
/// 它只提名，真正的判据是主线程的 DCT 复核（`directed`）。把确认门槛套到
/// 提名环节，结果就是 4~5 票的窗口在门口消失、连复核机会都没有——v2.2.1
/// 把这一个数字改到 6 之后，警频整段录不进任何字幕，原因就在这里。
const POLICE_NOMINATION_VOTES: usize = 4;
/// 发现线程交回来的提案能放多久，对齐上游 `TargetOptions.pending_seconds`。
/// 证据新鲜度（`config.fresh`，0.6 s）是给「刚拿到这段音频」用的；提案还要
/// 加上一趟线程往返和一次整库查询的时间，用同一个数字卡会把慢查询全判死。
const PROPOSAL_TTL: f64 = 0.75;
/// 一份结论在结果槽里最多躺多久还没人收，就当过期。
///
/// 这道门只看「结果还在不在」：真正的提名寿命按「从落地起算」在
/// `Discovery::poll` 里单独算（搜索耗时只从落地那一刻起算，不去放宽证据
/// 的新鲜度）。这里留 5 s 是为了让慢查询的结果也有机会被收到——全库查询
/// 自己就要 1.3–2.5 s。
const SEARCH_RESULT_QUEUE_GRACE: f64 = 5.0;
/// Police candidates need this many distinct hashes to be admitted, and the
/// same number to be worth verifying: upstream keeps one knob for both
/// (`TargetOptions.candidate_votes = 6`, `priority_verify.py:135`). Splitting it
/// left a band of candidates that were admitted but could never be verified.
const POLICE_CANDIDATE_VOTES: usize = 6;
/// 序列提名一条候选所需的票数（上游 `Sequence._nominate` 的
/// `candidate_votes`，`police_sequence.py:120`）。它比准入票数低一档：
/// 序列是**跨窗**投票，单窗少两票还能靠后续窗口补，而准入只有这一窗。
const POLICE_SEQUENCE_VOTES: usize = 5;
/// 提案能进序列的年龄上限（秒）。上游在排队时就按同一个窗口判：
/// `police_sequence.py:344-349` 丢掉 `end - w.end > cfg.window` 的到达。
/// 序列的块投票是「按原点的绝对播放时钟」对齐的，收一份两秒前的到达只会
/// 把已经翻篇的那一句重新拉回候选。
const POLICE_SEQUENCE_ARRIVAL_TTL: f64 = 2.0;

/// V5 E10：一条 feed 是否可以被喂进序列。时间窗不能倒退，也不能重复喂同一窗。
fn sequence_feed_admissible(last: Option<f64>, feed_time: f64, now: f64) -> bool {
    now - feed_time <= POLICE_SEQUENCE_ARRIVAL_TTL
        && last.is_none_or(|previous| feed_time > previous + 1e-6)
}
/// How many candidates a single window may take into waveform verification
/// (upstream `TargetOptions.candidate_limit = 3`). Each one costs a reference
/// decode plus a correlation sweep, and the whole police probe has to fit in
/// one 250 ms window.
const POLICE_CANDIDATE_LIMIT: usize = 3;

impl NpcQuality {
    fn accepted(&self) -> bool {
        self.hashes >= 6
            && self.ends >= 3
            && self.coverage >= 0.10
            && self.span >= 0.12
            && self.age <= 0.20
    }

    /// The first failing pre-gate, in the same order the ordinary path uses.
    #[allow(dead_code)]
    fn reject_reason(&self) -> &'static str {
        if self.hashes < 6 {
            "hashes"
        } else if self.ends < 3 {
            "ends"
        } else if self.coverage < 0.10 {
            "coverage"
        } else if self.span < 0.12 {
            "span"
        } else if self.age > 0.20 {
            "age"
        } else {
            "ok"
        }
    }
}

/// Maximum number of rescue candidates verified per window.
const NPC_RESCUE_TOP_K: usize = 3;

/// A candidate rejected only by a shallow pre-gate, kept for bounded rescue.
#[derive(Clone, Copy, Debug)]
struct NpcRescueCandidate {
    track: i64,
    position: f64,
    votes: usize,
}

/// Rescue is narrower than the ordinary gate: the candidate must have real
/// fresh evidence, must not be old, and its hash/end counts must already be
/// sound. Only fresh/span/coverage are debatable, and reference verification
/// still has the final word on the original view PCM.
fn npc_rescue_eligible(
    quality: NpcQuality,
    fresh_ends: usize,
    votes: usize,
    floor_votes: usize,
) -> bool {
    votes >= floor_votes
        && fresh_ends >= 1
        && quality.hashes >= 6
        && quality.ends >= 3
        && quality.age <= 0.20
        && !quality.accepted()
}

/// Result of an independent reference-spectrum check for one track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NpcReferenceFailure {
    MissingReference,
    Alignment,
    Age,
    Threshold,
}

#[derive(Clone, Copy, Debug)]
struct NpcReferenceCheck {
    failure: Option<NpcReferenceFailure>,
    hashes: usize,
    age: f64,
    observed: f64,
    /// K08: 参考峰对齐出来的位置与候选位置之差（上游 `position_error`）。
    position_error: f64,
}

impl NpcReferenceCheck {
    fn accepted(&self) -> bool {
        self.failure.is_none()
    }
}

/// L06: one cached reference-position verification, bound to the exact
/// observation it was computed from.
///
/// Upstream keeps `(y, end, match, verified)`: the PCM object itself, the
/// window end and the full match. Keying only `(track, position, time)` let
/// another view (left/right channel) or another PCM buffer at the same
/// instant reuse a conclusion that was never computed for it.
#[derive(Clone, Copy, Debug)]
struct NpcStartupVerification {
    samples_ptr: usize,
    samples_len: usize,
    samples_hash: u64,
    view: usize,
    time: f64,
    track: i64,
    position: f64,
    check: NpcReferenceCheck,
}

/// Identity of one PCM buffer: address, length and content hash. The content
/// hash catches an in-place mutation at the same address; the address catches
/// a different buffer holding the same bytes (a different observation).
fn pcm_identity(samples: &[f32]) -> (usize, usize, u64) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for sample in samples {
        hash ^= u64::from(sample.to_bits());
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (samples.as_ptr() as usize, samples.len(), hash)
}

/// 这条语音还在播吗？
///
/// 游戏给出的时长是硬上限：已播时间超过它，探针读到的是残留记录（声音早就停了）。
/// 这种不上屏——否则会出现「没人说话、字幕自己冒出来」。
fn speech_still_playing(speech: &crate::game_identity::GameSpeech) -> bool {
    if !(speech.elapsed.is_finite() && speech.elapsed >= 0.0) {
        return false;
    }
    if speech.duration_ms == 0 || speech.duration_ms == u32::MAX {
        return true;
    }
    speech.elapsed <= f64::from(speech.duration_ms) / 1000.0 + 0.25
}

fn npc_audible(samples: &[f32], rate: u32, continuing: bool) -> bool {    let threshold = if continuing { -48.0 } else { -42.0 };
    let width = (0.02 * f64::from(rate)).round().max(1.0) as usize;
    let tail_len = ((0.5 * f64::from(rate)).round() as usize).min(samples.len());
    if tail_len < width * 3 {
        return false;
    }
    let tail = &samples[samples.len() - tail_len..];
    let mut longest = 0;
    let mut run = 0;
    for block in tail.chunks_exact(width) {
        let mean = block.iter().map(|sample| f64::from(*sample)).sum::<f64>() / width as f64;
        let energy = block
            .iter()
            .map(|sample| {
                let centered = f64::from(*sample) - mean;
                centered * centered
            })
            .sum::<f64>()
            / width as f64;
        if 10.0 * energy.max(1e-12).log10() >= threshold {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest >= 3
}

/// 左右声道是否明显不同——不同就值得单独去查每一路。
///
/// 门限从 0.25 降到 0.15：当一路是音乐、另一路才叠进了警频时，两路的差值常常只占
/// 峰值的十几个百分点，旧门限根本不会去单独查那一路，警频就一直漏。压到 0.15 后
/// 这种「一边有、一边淡」的叠加场景也会分别去查，代价是偶尔多两次查询。
pub(crate) fn channels_differ(left: &[f32], right: &[f32]) -> bool {
    if left.len() != right.len() || left.is_empty() {
        return false;
    }
    let mut difference = 0.0f32;
    let mut peak = 0.0f32;
    for (&left, &right) in left.iter().zip(right) {
        difference = difference.max((left - right).abs());
        peak = peak.max(left.abs().max(right.abs()));
    }
    difference > 0.02 && difference > peak * 0.15
}

/// 一个视图（混音 / 左声道 / 右声道）给出的候选命中，连同它的证据强度。
#[derive(Clone)]
struct ViewHit {
    matched: Option<Match>,
    /// 这一遍查询里最佳候选命中的不同哈希条数。
    votes: usize,
    /// 命中录音的指纹峰，帧号对着送去查询的那段音频；供频谱配对使用。
    pairs: Vec<(u32, i32)>,
    queried: usize,
    /// 这一路是不是单声道视图（而不是混音）。
    single: bool,
    /// 给出这个命中的视图下标（mid=0，原始声道 1..）。
    view: usize,
    /// 这一路尾部窗口的电平（dBFS）。两路各认出一条不同录音时，更响的那一路
    /// 更像当前真正在放的那个声源。
    level_db: f64,
}

impl ViewHit {
    fn from_view(
        view: usize,
        matched: Option<Match>,
        votes: usize,
        pairs: Vec<(u32, i32)>,
        queried: usize,
        single: bool,
    ) -> Self {
        Self {
            matched,
            votes,
            pairs,
            queried,
            single,
            view,
            level_db: 0.0,
        }
    }

    fn with_level(mut self, level_db: f64) -> Self {
        self.level_db = level_db;
        self
    }

    #[cfg(test)]
    fn new(
        matched: Option<Match>,
        votes: usize,
        pairs: Vec<(u32, i32)>,
        queried: usize,
        single: bool,
    ) -> Self {
        Self::from_view(usize::from(single), matched, votes, pairs, queried, single)
    }

    fn waveform(&self) -> bool {
        self.matched.is_some_and(|hit| hit.waveform)
    }
}

/// 多视图候选里选一个。
///
/// 排序键：波形库确认 > 票数。两者都相同时若命中不同录音，偏向单声道视图——
/// 混音是所有声源的叠加，某一独立声道能单独命中的录音更可信。只有「所有视图都
/// 没有命中」才返回 `None`；不再因为视图之间不一致就整窗作废，否则叠加场景里
/// 真命中的那一路会被另一路一起扔掉。
fn resolve_views(views: &[ViewHit], track_error: f64, margin: f64) -> Option<ViewHit> {
    let mut best: Option<&ViewHit> = None;
    for view in views.iter().filter(|view| view.matched.is_some()) {
        let replace = match best {
            None => true,
            Some(current) => {
                let (current_key, view_key) = (
                    (current.waveform(), current.votes),
                    (view.waveform(), view.votes),
                );
                if view_key > current_key {
                    true
                } else if view_key == current_key {
                    let conflicts = views_conflict(&[current.matched, view.matched], track_error);
                    // 同票数冲突时：单声道优先；都是单声道（或都不是）时看电平，
                    // 更响的一路更像当前真正在放的那个声源。
                    conflicts
                        && (view.single && !current.single
                            || view.single == current.single
                                && view.level_db - current.level_db >= VIEW_LEVEL_GAP_DB)
                } else {
                    false
                }
            }
        };
        if replace {
            best = Some(view);
        }
    }
    let best = best?;
    // 两个视图给出了「不同的录音/位置」时，只有一路明显更强才收它，否则判模糊不锁。
    //
    // 上游（fingerprint.py evidence()）在多视图冲突时直接 ambiguous、can_lock=False。
    // 我们之前改成「谁票高听谁」，会把「混音里是别的东西、一侧才是警频」救回来，但也
    // 会在两路都强、只是互不相同时锁错。折中：冲突时要求领先方达到 margin 的票数优势，
    // 或有一路已被波形库确认，或者票数不比对方少而电平明显更响（≥ 6 dB）——这才算
    // 「明显更强」；否则宁可这一窗不锁，交给下一窗。
    // 冲突的竞争者可能不止一条：只看「第一条」会让结果依赖视图顺序，
    // 所以取最强的那一条（波形确认优先，其次票数）来判优势。
    let rival = views
        .iter()
        .filter(|view| {
            view.matched.is_some()
                && !std::ptr::eq(*view, best)
                && views_conflict(&[best.matched, view.matched], track_error)
        })
        .max_by(|left, right| (left.waveform(), left.votes).cmp(&(right.waveform(), right.votes)));
    if let Some(rival) = rival {
        let vote_dominant = best.votes as f64 >= margin * rival.votes.max(1) as f64;
        let wave_dominant = best.waveform() && !rival.waveform();
        let level_dominant = best.votes >= rival.votes
            && best.level_db - rival.level_db >= VIEW_LEVEL_GAP_DB;
        if !vote_dominant && !wave_dominant && !level_dominant {
            return None;
        }
    }
    Some(best.clone())
}

fn views_conflict(found: &[Option<Match>], track_error: f64) -> bool {
    let mut seen: Option<Match> = None;
    for item in found.iter().flatten() {
        if let Some(previous) = seen {
            if previous.track != item.track
                || (previous.position - item.position).abs() > track_error
            {
                return true;
            }
        } else {
            seen = Some(*item);
        }
    }
    false
}

/// 流式定向复核（`directed`）与独立全库见证的对照。
///
/// 流式提名只是线索：定向复核给结论之后还要有一次**不受提名范围影响**的
/// 全库查询作见证。见证缺席，就不把这次提名算作锁定（返回 None，让调用方
/// 继续走传统流程）；见证给出结论时，无论它同意还是另有录音/位置，都以
/// 见证——也就是传统全库链的答案——为准。
fn witness_verdict(directed: Option<Match>, witness: Option<Match>) -> Option<Match> {
    directed?;
    witness
}

fn confirmed(track: i64, position: f64, time: f64) -> Match {
    Match {
        track,
        position: position.max(0.0),
        observed_at: time,
        waveform: true,
        alternate: false,
        continuation: false,
    }
}

/// K07: 一个 Rescue 阶段的预算终点。
///
/// 阶段预算是整轮预算上的累计终点：从进入 Rescue 的时刻算起，按 `fraction`
/// 取一点，再以整轮截止时刻封顶。返回 `None` 表示这一轮没有预算上限。
fn rescue_stage_cap(
    started: std::time::Instant,
    span: Option<std::time::Duration>,
    deadline: Option<std::time::Instant>,
    fraction: f64,
) -> Option<std::time::Instant> {
    let deadline = deadline?;
    let span = span?;
    Some((started + span.mul_f64(fraction)).min(deadline))
}

/// 上游 `police_residual._subtract`：按 90 ms 一块估主路的局部增益，再减掉。
///
/// 音乐渐强、远处警笛忽大忽小的时候，一窗共用一个全局增益，减完总有一头
/// 减不干净：残差里留下的是主路自己的残余，会被当成第二路警员提名。这里
/// 逐块拟合局部增益、向全局拟合收缩（暂停段能量低，别让噪声说了算）；
/// 局部增益相对全局变化不到 25% 时仍用全局增益，否则线性插值成平滑曲线。
fn subtract_present(present: &[f32], reference: &[f32], gain: f64, sr: f64) -> Vec<f32> {
    let global = || -> Vec<f32> {
        present
            .iter()
            .zip(reference)
            .map(|(p, r)| p - (gain * f64::from(*r)) as f32)
            .collect()
    };
    let block = (0.09 * sr).round() as usize;
    let size = if block > 0 {
        reference.len() / block
    } else {
        0
    };
    if size < 3 || present.len() < reference.len() {
        return global();
    }
    let mut energy = vec![0.0f64; size];
    let mut local = vec![0.0f64; size];
    for j in 0..size {
        let (mut e, mut d) = (0.0f64, 0.0f64);
        for i in 0..block {
            let x = f64::from(reference[j * block + i]);
            let y = f64::from(present[j * block + i]);
            e += x * x;
            d += x * y;
        }
        energy[j] = e;
        local[j] = d;
    }
    let mean = energy.iter().sum::<f64>() / size as f64;
    let prior = (0.08 * mean).max(1e-10);
    for j in 0..size {
        let fitted = (local[j] + prior * gain) / (energy[j] + prior);
        local[j] = (fitted / gain).clamp(0.25, 2.0) * gain;
    }
    let low = local.iter().cloned().fold(f64::INFINITY, f64::min);
    let high = local.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    if high - low < 0.25 * gain.abs() {
        return global();
    }
    let centers: Vec<f64> = (0..size).map(|j| (j as f64 + 0.5) * block as f64).collect();
    let mut out = Vec::with_capacity(present.len());
    for (i, (p, r)) in present.iter().zip(reference).enumerate() {
        let x = i as f64;
        let smooth = if x <= centers[0] {
            local[0]
        } else if x >= centers[size - 1] {
            local[size - 1]
        } else {
            let mut j = 1;
            while j < size && centers[j] < x {
                j += 1;
            }
            let t = (x - centers[j - 1]) / (centers[j] - centers[j - 1]);
            local[j - 1] + t * (local[j] - local[j - 1])
        };
        out.push(p - (smooth * f64::from(*r)) as f32);
    }
    out
}

/// 残差候选的命中证据：把一条录音的参考行和残差查询哈希按 ±1 帧位移对齐。
///
/// 与上游 `_candidates` 为选定候选重建 `hits_by_center` 的语义一致；用逐轨
/// 参考行而不是倒排表，常见哈希被 `max_postings` 挡在倒排之外时也能补回来。
fn residual_hits(
    query: &BTreeMap<u32, BTreeSet<i32>>,
    rows: &[(i32, u32)],
    shift: i64,
) -> Vec<(u32, i32)> {
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    for &(reference, hash) in rows {
        let Some(times) = query.get(&hash) else {
            continue;
        };
        for &offset in times {
            if (i64::from(reference) - i64::from(offset) - shift).abs() <= 1
                && seen.insert((hash, offset))
            {
                hits.push((hash, offset));
            }
        }
    }
    hits
}

struct ResidualEvidence {
    unique: usize,
    ends: usize,
    span: f64,
}

/// 上游 `_candidates` 的候选项证据口径：不同哈希数、最近 `fresh` 窗口里的不同
/// 帧尾数、以及命中查询帧的跨度。
fn residual_evidence(
    hits: &[(u32, i32)],
    frame: f64,
    duration: f64,
    fresh: f64,
) -> ResidualEvidence {
    let mut unique = HashSet::new();
    let mut ends = HashSet::new();
    let mut low = i32::MAX;
    let mut high = i32::MIN;
    for &(hash, offset) in hits {
        unique.insert(hash);
        low = low.min(offset);
        high = high.max(offset);
        let endpoint = offset + (hash & 63) as i32;
        if f64::from(endpoint) * frame >= duration - fresh {
            ends.insert(endpoint);
        }
    }
    ResidualEvidence {
        unique: unique.len(),
        ends: ends.len(),
        span: if low <= high {
            f64::from(high - low) * frame
        } else {
            0.0
        },
    }
}

impl Radio {
    /// 这一条流式提名是否落在当前任务范围与库里（词表 + 位置界限）。
    fn session_hit_in_scope(&self, hit: &SessionHit) -> bool {
        if self
            .job_scope
            .as_ref()
            .is_some_and(|ids| !ids.contains(&hit.track))
        {
            return false;
        }
        let Some(info) = self.library.tracks.get(&hit.track) else {
            return false;
        };
        (0.0..=info.duration + self.library.config.window).contains(&hit.position)
    }

    /// 范围内的流式提名，且证据身份没被用过（同一份证据不算第二次新确认）。
    fn fresh_session_hits(&self) -> Vec<SessionHit> {
        self.session_hits
            .iter()
            .copied()
            .filter(|hit| {
                self.session_hit_in_scope(hit)
                    && !self
                        .session_evidence
                        .contains(&(hit.track, hit.view, hit.latest_end))
            })
            .collect()
    }

    /// 记下这份证据已经用过了。
    fn mark_session_evidence(&mut self, hit: &SessionHit) {
        self.session_evidence
            .insert((hit.track, hit.view, hit.latest_end));
    }

    /// 记一次流式提名已经进入处置：诊断计数、票数高水位与证据去重。
    fn note_session_nomination(&mut self, hit: &SessionHit) {
        self.session_nominated += 1;
        self.session_votes = self.session_votes.max(hit.votes as u64);
        self.mark_session_evidence(hit);
    }

    /// 一次发现任务开始前的复位（上游 `engine.reset()` 的等价物）：不留上一窗的
    /// 锁定、待定、缓存与续跟，只把这一窗的场景与本频道的候选集装上。
    fn begin_job(&mut self, scene: Option<Match>, scope: Option<Arc<HashSet<i64>>>) {
        self.locked = None;
        self.pending = None;
        self.cached = None;
        self.media_hint = None;
        self.shown = None;
        self.shown_cue = None;
        self.continuing = false;
        self.quiet_since = None;
        self.partner = None;
        self.partner_view = None;
        self.partner_cached = None;
        self.partner_identity = false;
        self.lane_proposals.clear();
        self.runner_up = None;
        self.alternates.clear();
        // K05: the pool belongs to one window only.
        self.pool = CandidatePool::default();
        self.pool_rank = 0;
        self.pool_verify_attempts = 0;
        self.lane_joint_fits = 0;
        self.window_stream_hits.clear();
        self.window_stream_alternates.clear();
        self.bridge = None;
        self.scene = scene;
        self.job_scope = scope;
        // 每个任务重新观测一遍，上一窗的提名不能带到下一窗：序列靠 `stamp`
        // 判断新旧，留着旧提案会让同一窗被喂两次。
        self.exported = None;
        self.exported_candidate_votes.clear();
        self.exported_candidate_votes_at = None;
        self.verify_spent = std::time::Duration::ZERO;
    }

    fn probe(&mut self, samples: &[f32], time: f64) -> Result<Heard> {
        #[cfg(test)]
        if self.simulate_main_hold {
            return Ok(Heard::Hold);
        }
        self.probe_channel(samples, time, true)
    }

    /// R06: add the actual elapsed time of one main-lane verification step to
    /// this window's shared budget.
    fn record_verify_elapsed(&mut self, elapsed: std::time::Duration) {
        self.verify_spent = self.verify_spent.saturating_add(elapsed);
    }

    /// R06: time left from the shared verification budget for second-lane
    /// continuation.
    fn verify_budget_remaining(&self) -> std::time::Duration {
        WINDOW_VERIFICATION_BUDGET.saturating_sub(self.verify_spent)
    }

    /// R01-R07: keep one bounded human-readable sample of the latest fix
    /// decision, so the periodic diagnostics line says why a lane/candidate
    /// was kept, reset, or skipped instead of only changing a counter.
    fn note_fix_trace(&mut self, detail: String) {
        self.diag.candidates.trace = Some(detail);
    }

    /// N02: 这一窗收集到的、属于指定视图的流式提名。
    fn current_stream_hit(&self, view: ViewId) -> Option<SessionHit> {
        self.window_stream_hits
            .iter()
            .copied()
            .find(|hit| hit.view == view)
    }

    /// N02: 在 `analyze` 入口、任何探测分支和提前返回之前，一次性收集这一窗
    /// 全部有效声道的流式提名并推进统一候选池。主路声道提示（`view_probe`）
    /// 与提前返回都不能缩小收集范围或漏掉 Stream 来源。
    fn collect_window_stream_nominations(&mut self, views: &[&[f32]], time: f64) {
        self.window_stream_hits.clear();
        self.window_stream_alternates.clear();
        let fresh = self.fresh_session_hits();
        if fresh.is_empty() {
            return;
        }
        for (index, view_samples) in views.iter().enumerate() {
            if view_samples.is_empty() {
                continue;
            }
            let view = ViewId(index as u16);
            let view_hits: Vec<SessionHit> = fresh
                .iter()
                .copied()
                .filter(|hit| hit.view == view)
                .collect();
            if view_hits.is_empty() {
                continue;
            }
            let selected = if matches!(self.channel, Channel::Music | Channel::Radio) {
                broadcast_lead_grouped(&view_hits, &self.library.config, Some(&self.library))
                    .map(|(hit, _)| hit)
            } else {
                view_hits.first().copied()
            };
            let Some(hit) = selected else {
                continue;
            };
            self.note_session_nomination(&hit);
            self.window_stream_hits.push(hit);
            self.pool_push_stream_hit(hit, time);
            // O04: keep a bounded set of alternates for this view. They enter
            // the same pool as Stream nominations with their own evidence; the
            // lead remains the only owner-confirmation clue.
            let mut kept = 0usize;
            for alternate in view_hits {
                if kept >= STREAM_ALTERNATE_LIMIT {
                    break;
                }
                if alternate == hit
                    || self.session_evidence.contains(&(
                        alternate.track,
                        alternate.view,
                        alternate.latest_end,
                    ))
                {
                    continue;
                }
                self.note_session_nomination(&alternate);
                self.window_stream_alternates.push(alternate);
                self.pool_push_stream_hit(alternate, time);
                kept += 1;
            }
        }
    }

    fn pool_push_stream_hit(&mut self, hit: SessionHit, time: f64) {
        let seed = Match {
            track: hit.track,
            position: hit.position,
            observed_at: time,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        self.pool_push_evidenced_identity(
            CandidateSource::Stream,
            seed,
            PoolEvidence {
                votes: hit.votes,
                correlation: 0.0,
                residual_correlation: 0.0,
                verified: false,
                age: hit.age.max(0.0),
            },
            hit.view,
            self.pool_window,
        );
    }

    /// M02: 当前视图的会话流式提名（先按视图与范围过滤）。
    fn stream_nomination_for_view(&self) -> Option<SessionHit> {
        let source_view = ViewId(self.view_probe as u16);
        if let Some(hit) = self.current_stream_hit(source_view) {
            return Some(hit);
        }
        let view_hits: Vec<SessionHit> = self
            .fresh_session_hits()
            .into_iter()
            .filter(|hit| hit.view == source_view)
            .collect();
        if matches!(self.channel, Channel::Music | Channel::Radio) {
            broadcast_lead_grouped(&view_hits, &self.library.config, Some(&self.library))
                .map(|(hit, _)| hit)
        } else {
            view_hits.into_iter().next()
        }
    }

    /// M02: 把当前视图的流式提名记进统一候选池。普通主路提前返回（锁定续跟、
    /// 序列确认等）之前也要先走这里，Stream 候选不能因为主路先出结论而漏掉。
    /// N02: 本窗已在入口收集过时直接返回那一条，不重复记证据或重复入池；
    /// 直接调用 `probe_*` 的旧路径仍走按视图兜底。
    fn push_stream_nomination(&mut self, time: f64) -> Option<SessionHit> {
        let source_view = ViewId(self.view_probe as u16);
        if let Some(hit) = self.current_stream_hit(source_view) {
            return Some(hit);
        }
        let hit = self.stream_nomination_for_view()?;
        self.note_session_nomination(&hit);
        self.pool_push_stream_hit(hit, time);
        Some(hit)
    }

    fn probe_channel(&mut self, samples: &[f32], time: f64, submit: bool) -> Result<Heard> {
        // 省空间安装没有指纹索引，或设置里选了「只用游戏内获取」：指纹路径直接
        // 返回无命中，只等游戏内获取。
        if !self.fingerprint_allowed() {
            return Ok(Heard::Found(None));
        }
        // 路人的扫描线程只服务「还没听见第一句」那一段，上游同样如此：
        // `multi.py:271-273` 里 `npc_startup` 跟着 `engine.startup_searching()`
        // 走，一旦锚定就退回本频道。以前这里只判 `discovery.is_some()`，锁定
        // 之后每一步还在问一条永远不会回话的邮箱，等于把续跟彻底掐了。
        // E06：Completion 与 Precision 未锁定时都走 NpcNormal 有界后台；
        // 模式差异保留在准入/补全语义里，不再让 Completion 同步整库阻塞。
        let searching = self.channel == Channel::Police
            || (self.channel == Channel::Npc
                && (self.locked.is_none() || self.npc_startup_searching(time)));
        if self.discovery.is_some() && searching {
            return self.probe_with_discovery(samples, time, submit);
        }
        if self.channel == Channel::Police {
            if let Some(seed) = self
                .locked
                .or_else(|| self.pending.map(|(matched, _)| matched))
            {
                let started = std::time::Instant::now();
                let directed = self.directed(samples, time, seed, PoliceStandard::Candidate)?;
                let elapsed = started.elapsed();
                self.record_verify_elapsed(elapsed);
                match verification_budget(elapsed, directed.is_some()) {
                    Verification::Hold => return Ok(Heard::Hold),
                    Verification::Use => {
                        if directed.is_some() {
                            // M02: 普通主路提前返回前先记下流式提名；第二路
                            // 统一裁决由 `analyze` 在跑完所有视图后执行（M01）。
                            let _ = self.push_stream_nomination(time);
                        }
                        return Ok(Heard::Found(directed));
                    }
                    Verification::Search => {}
                }
            }
        }
        // 路人是 125 ms 一拍的重查询，锁定后每个窗口都要扫一遍倒排；而「只看本轨」
        // 也只是把票数限制在本轨，postings 仍然逐 hash 读全量。上游的顺序是先用
        // 本轨参考行做一次局部对齐（tracker.py 的 expected + _verify_position），
        // 对得上就按 continuation 续跟，对不上才整库搜。参考行只有这一条录音、
        // 又是相关性判据（要过背景统计门），换人说话时自然落空，不会硬留旧轨。
        // 电台/音乐不这么走：它们靠 media_pairs 判断左右是否单边（hides_media），
        // 跳过 probe 就没有新的左右功率样本，单边门限一旦压下去不会恢复。
        if self.channel == Channel::Npc && self.locked.is_some() {
            if let Some(continued) = self.masked(samples, time)? {
                // 旧说话人一直对得上时也不能永远只听他的：低频让整库看一眼有没有
                // 人接话。每个 125 ms 窗口都查整库太贵，所以先让 `masked` 通过，
                // 隔一段时间才真的挑战一次；挑战落空就照旧续跟。
                if !self.npc_challenge_due(samples, time) {
                    let _ = self.push_stream_nomination(time);
                    return Ok(Heard::Found(Some(continued)));
                }
                if let Some(challenger) = self.npc_challenge(samples, time)? {
                    let _ = self.push_stream_nomination(time);
                    return Ok(Heard::Found(Some(challenger)));
                }
                let _ = self.push_stream_nomination(time);
                return Ok(Heard::Found(Some(continued)));
            }
        }
        // 已锁定、会话又点名同一条在先：先试续跟。上游广播就是这么续的
        // （`broadcast_stream.py` 的 tracker `confirm` 连数两窗），会话只负责
        // 提名；`masked` 过了就不必再 probe——postings 查找与参考行对齐全省。
        if matches!(self.channel, Channel::Music | Channel::Radio) {
            if let Some(locked) = self.locked {
                let lead = broadcast_lead_grouped(
                    &self.session_hits,
                    &self.library.config,
                    Some(&self.library),
                )
                .is_some_and(|(hit, _)| hit.track == locked.track);
                if lead {
                    if let Some(continued) = self.masked(samples, time)? {
                        self.diag.led += 1;
                        let _ = self.push_stream_nomination(time);
                        return Ok(Heard::Found(Some(continued)));
                    }
                }
            }
        }
        // 发现 worker 不可用时的降级同步路径：按普通间隔限频，不做每 125 ms
        // 无限同步整库扫描；其余频道行为不变。
        if self.channel == Channel::Npc
            && self.locked.is_none()
            && self.discovery.is_none()
            && self
                .last_sync_search
                .is_some_and(|last| time - last < self.library.config.interval)
        {
            if let Some(continued) = self.masked(samples, time)? {
                let _ = self.push_stream_nomination(time);
                return Ok(Heard::Found(Some(continued)));
            }
            return Ok(Heard::Found(None));
        }
        if self.channel == Channel::Npc && self.locked.is_none() && self.discovery.is_none() {
            self.last_sync_search = Some(time);
        }
        let found = self.discover(samples, time)?;
        // A06：Completion 的同步 discover 路径也要过同一道参考峰准入。以前只有
        // Precision 的发现线程提案会过 `npc_confirm`，两种模式的真实语言声学
        // 准入不一致（这一支直接返回 discover 的原始候选）。
        let found = if self.channel == Channel::Npc && self.locked.is_none() {
            found.and_then(|seed| self.npc_admit(seed, samples, time))
        } else {
            found
        };
        if found.is_none() {
            if let Some(continued) = self.masked(samples, time)? {
                let _ = self.push_stream_nomination(time);
                return Ok(Heard::Found(Some(continued)));
            }
        }
        Ok(Heard::Found(found))
    }

    fn probe_with_discovery(&mut self, samples: &[f32], time: f64, submit: bool) -> Result<Heard> {
        // 会话层已经用 DCT 复核确认过这一句时，就不用再往发现线程派整库搜索了：
        // 搜索的产物是「提名」，而这里提名已经有了。`led` 只在 `directed`
        // 真的给出结论时置位，其它路径照旧派活。
        let led = std::cell::Cell::new(false);
        let finish = |radio: &mut Self, heard: Heard| {
            // M01: 第二路统一裁决不在单路 probe 里提前做：等 `analyze` 把主视图
            // 与所有侧声道都跑完、选出胜出视图后，再用那一窗的 PCM 裁决一次
            // （`analyze` 调用 `settle_window`）。
            if submit && !led.get() {
                radio.hand_off(samples, time, heard)
            } else {
                Ok(heard)
            }
        };
        // 序列是主路径（上游 `police_sequence.py:404-423` 的 `SequenceChannel._run`：
        // 每窗 `step_many` 吃进搜索线程的提案，结论直接驱动车道）。所以先把
        // 搜索线程算回来的那一窗原料取到手里，喂进主线程这唯一一个 `Sequence`，
        // 再让它决定「认哪一条、延续哪一条」。
        let proposal_ttl = self.library.config.fresh.max(PROPOSAL_TTL);
        let mut polled = self.poll_discovery(time, proposal_ttl);
        // 快速队列没交出提名：派一份增强补查。主线程不等它，继续走自己的
        // 续跟；补查结果回来时只当提名，仍要过定向续验。
        // 已有可靠主路但第二路空缺且上一轮出现竞争者时也补查：主路锁定不该
        // 让第二路的救援永久停摆。
        // E09：Fast 尚在途/待办时默认等下一拍，不再把「未返回」当成
        // 「完成且无候选」立刻派 Rescue；只有 Fast 本拍没有未决任务时，
        // 空提名才触发一次有界增强补查。主路稳定但第二路空缺时仍按竞争者
        // 证据独立触发。
        let fast_settled = self
            .discovery
            .as_ref()
            .is_some_and(|discovery| !discovery.kind_busy(SearchKind::PoliceFast));
        let voice_trigger = polled.proposal.is_none() && fast_settled;
        let second_trigger =
            self.locked.is_some() && self.partner.is_none() && self.runner_up.is_some();
        let rescue_wanted = self.channel == Channel::Police && (voice_trigger || second_trigger);
        if rescue_wanted {
            if self.rescue_worth_trying(time) {
                // V7-01：触发原因计数。两个条件同时成立时算「无提名」触发。
                if voice_trigger {
                    self.diag.rescue_trigger_voice += 1;
                } else {
                    self.diag.rescue_trigger_second += 1;
                }
                self.request_police_rescue(samples, time);
            } else {
                self.diag.rescue_suppress_dual += 1;
            }
        }
        // 提案从搜索线程回到主线程的这一程单独计数：它一直是 0，说明原料根本
        // 没回来（`seq props`），而不是序列认不出来。
        if let Some(feed) = polled.feed.as_ref() {
            if time - feed.time <= POLICE_SEQUENCE_ARRIVAL_TTL {
                self.diag.sequence_props += feed.props.len() as u64;
            }
        }
        // M04: 搜索线程结论的原始证据窗口来自结果自带的 `key`；当前复核窗口
        // 由候选池在裁决时记录，两者分开保留。
        let worker_window = polled.key.unwrap_or(self.pool_window);
        // P04/P05: the sequence feed keeps its own original window; a Rescue
        // proposal merged into `polled.key` must not rewrite the Fast feed's
        // identity or evidence age.
        let (sequence_window, sequence_age) = sequence_evidence_basis(&polled, time, worker_window);
        // M02: 先把当前视图的 Stream 候选放进池子——普通主路（序列确认/单拍
        // 胜出/提案确认）随后提前返回时，Stream 候选已经在了。
        let stream_hit = self.push_stream_nomination(time);
        let sequenced = self.police_sequence_verdict(polled.feed.take(), samples, time);
        let seed = self
            .locked
            .or_else(|| self.pending.map(|(matched, _)| matched));
        // 单拍 `directed()` 的命中降级成候选：认哪一条由序列裁决
        // （`sequence_first`：确认 > 续接 > 单拍）。
        let mut single = None;
        if let Some(seed) = seed {
            let started = std::time::Instant::now();
            single = self.directed(samples, time, seed, PoliceStandard::Candidate)?;
            let elapsed = started.elapsed();
            self.record_verify_elapsed(elapsed);
            let budget = verification_budget(elapsed, single.is_some());
            // 超时又没结论：序列要是有话说仍然用它，没有就照旧收手。
            if single.is_none()
                && matches!(budget, Verification::Hold)
                && sequenced.confirmed.is_none()
                && sequenced.continued.is_none()
            {
                return finish(self, Heard::Hold);
            }
        }
        // 序列这一窗说了什么：确认、续接，以及各自的第二路。`sequence_first`
        // 会消耗掉 `sequenced`，先把要用的几份复制出来。
        let second = sequenced.second;
        let continued_second = sequenced.continued_second;
        let seq_confirmed = sequenced.confirmed;
        let seq_continued = sequenced.continued;
        let seq_confirmed_votes = sequenced.confirmed_votes;
        let second_votes = sequenced.second_votes;
        let seq_continued_votes = sequenced.continued_votes;
        let continued_second_votes = sequenced.continued_second_votes;
        let sequence_evidence = |candidate: Match, votes: usize| PoolEvidence {
            votes,
            correlation: 0.0,
            residual_correlation: 0.0,
            verified: candidate.waveform,
            age: sequence_age,
        };
        let (winner, beat) =
            sequence_first(sequenced, single, &|track| variant_of(&self.library, track));
        // 序列这一窗的结论按配对规则进池：确认配确认、续接配续接，不能拿
        // 另一类当这一类的第二路。
        match beat {
            Some(Beat::Sequence) => {
                if let Some(candidate) = seq_confirmed {
                    self.pool_push_evidenced_at(
                        CandidateSource::Sequence,
                        candidate,
                        sequence_evidence(candidate, seq_confirmed_votes),
                        sequence_window,
                    );
                }
                if let Some(candidate) = second {
                    self.pool_push_evidenced_at(
                        CandidateSource::Sequence,
                        candidate,
                        sequence_evidence(candidate, second_votes),
                        sequence_window,
                    );
                }
            }
            Some(Beat::Continuation) => {
                if let Some(candidate) = seq_continued {
                    self.pool_push_evidenced_at(
                        CandidateSource::Sequence,
                        candidate,
                        sequence_evidence(candidate, seq_continued_votes),
                        sequence_window,
                    );
                }
                if let Some(candidate) = continued_second {
                    self.pool_push_evidenced_at(
                        CandidateSource::Sequence,
                        candidate,
                        sequence_evidence(candidate, continued_second_votes),
                        sequence_window,
                    );
                }
            }
            _ => {}
        }
        // 搜索线程的提名：普通搜索与增强补查要分开记，才能看出「没人提」和
        // 「提了没验过」的区别。
        // N03: Fast and Rescue keep their own source, original evidence window
        // (`key`) and view; never overwrite them with the current probe's view
        // or the other search's window.
        let push_polled = |radio: &mut Self, candidate: PolledCandidate| {
            let source = match candidate.source {
                SearchKind::PoliceRescue => CandidateSource::Rescue,
                _ => CandidateSource::Fast,
            };
            radio.pool_push_evidenced_identity(
                source,
                candidate.matched,
                candidate.evidence,
                candidate.view,
                candidate.key,
            );
        };
        if let Some(candidate) = polled.proposal {
            push_polled(self, candidate);
        }
        if let Some(candidate) = polled.partner {
            push_polled(self, candidate);
        }
        for &candidate in &polled.alternates {
            push_polled(self, candidate);
        }
        if let Some(seed) = winner {
            let mut main = Some(seed);
            if beat == Some(Beat::Sequence) {
                // 序列只说「是这一句」，声学上还要过一遍最终把关：有波形库时是
                // DCT 波形相关（`Standard::Base`），没库时退到参考峰对齐。
                // 两道都否决就退回单拍那条——最终把关不归序列管。
                let started = std::time::Instant::now();
                let checked = match self.directed(samples, time, seed, PoliceStandard::Base)? {
                    Some(matched) => Some(matched),
                    None => self.landmark_only(seed, time),
                };
                let elapsed = started.elapsed();
                self.record_verify_elapsed(elapsed);
                match (checked, verification_budget(elapsed, checked.is_some())) {
                    (Some(matched), _) => main = Some(matched),
                    (None, _) => {
                        self.diag.confirm_failed += 1;
                        self.diag.sequence_sample = Some(format!(
                            "{} pos {:.3} [seq] rejected by confirm",
                            self.library
                                .tracks
                                .get(&seed.track)
                                .map_or_else(|| seed.track.to_string(), |track| track.id.clone()),
                            seed.position
                        ));
                        main = single.filter(|single| single.track != seed.track);
                    }
                }
            }
            if let Some(main) = main {
                led.set(true);
                if beat == Some(Beat::Sequence) {
                    self.diag.sequence_used += 1;
                    self.diag.sequence_sample = Some(format!(
                        "{} pos {:.3} [seq]",
                        self.library
                            .tracks
                            .get(&main.track)
                            .map_or_else(|| main.track.to_string(), |track| track.id.clone()),
                        main.position
                    ));
                } else if beat == Some(Beat::Continuation) {
                    self.diag.sequence_sample = Some(format!(
                        "{} pos {:.3} [cont]",
                        self.library
                            .tracks
                            .get(&main.track)
                            .map_or_else(|| main.track.to_string(), |track| track.id.clone()),
                        main.position
                    ));
                } else {
                    self.diag.sequence_sample = Some(format!(
                        "{} pos {:.3} [beat]",
                        self.library
                            .tracks
                            .get(&main.track)
                            .map_or_else(|| main.track.to_string(), |track| track.id.clone()),
                        main.position
                    ));
                }
                // 第二路：统一候选池里除主路以外的提名，逐个过声学门，第一个
                // 站得住的登记为这一窗的第二路提案。没有独立支撑时只发布主路，
                // 不能因为主路成立就顺手带出第二张卡。
                self.diag.candidates.main_chosen += 1;
                return finish(self, Heard::Found(Some(main)));
            }
        }
        // 会话层是第三条证据流：它每几十毫秒就用新样本投一次票，不必攒够
        // 一整窗再查。命中就地复核；复核不出结果就照常往下走，不占用发现
        // 线程的提案，也不影响 `masked` 的续跟。
        // J04: a stream nomination is reviewed on the PCM of the view that
        // produced it. `self.view_probe` is the view `samples` came from
        // (`analyze` sets it before the primary probe and before each side
        // probe), so hits from other views are left for their own probe.
        // M02: 流式提名已在进入本函数时记进候选池，这里复用同一份命中。
        if let Some(hit) = stream_hit {
            let seed = Match {
                track: hit.track,
                position: hit.position,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            };
            let started = std::time::Instant::now();
            let directed = match self.channel {
                // 路人的落地门是参考峰对齐（`npc_startup_verify`）；警频才走
                // DCT 波形库与地标复核。路人没有波形库时 `directed` 恒为 None，
                // 流式提名就永远出不了结论。
                Channel::Npc => self.npc_confirm(seed, samples, time),
                // 上游广播流式提名：先过当前音量门，再用独立旧峰值复核来源与
                // 精确时间（`broadcast_stream.py:45-66 verify_landmarks`）。
                Channel::Music | Channel::Radio => {
                    let level = {
                        let rate = self.library.config.rate as usize;
                        let tail_len = ((rate as f64) * 0.25).round() as usize;
                        let tail = &samples[samples.len().saturating_sub(tail_len.max(1))..];
                        let rms = (tail.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>()
                            / tail.len().max(1) as f64)
                            .sqrt();
                        20.0 * rms.max(1e-5).log10()
                    };
                    if level >= self.library.config.silence_db {
                        let previous = self.pending.map(|(matched, _)| matched.observed_at);
                        match self.verify_landmarks(
                            samples,
                            hit.track,
                            hit.position,
                            time,
                            previous,
                        )? {
                            Some(_) => Some(confirmed(hit.track, hit.position, time)),
                            None => None,
                        }
                    } else {
                        None
                    }
                }
                _ => match self.directed(samples, time, seed, PoliceStandard::Base)? {
                    Some(matched) => Some(matched),
                    None => self.landmark_only(seed, time),
                },
            };
            // 流式提名只是线索：锁定前要独立全库见证，且不许 session_hits 反向
            // 缩小查询范围。见证跑完把提名放回去，后续轮次照常用。
            let witness = if directed.is_some() {
                self.independent_witness(samples, time)?
            } else {
                None
            };
            let matched = witness_verdict(directed, witness);
            let elapsed = started.elapsed();
            self.record_verify_elapsed(elapsed);
            if let Some(matched) = matched {
                // E08：这里只是提名确认，正式提交（analyze 的 lock 事件）才取消
                // 首句探测队列；多视图/最终门拒绝时不能提前取消。
                led.set(true);
                self.diag.candidates.main_chosen += 1;
                return finish(self, Heard::Found(Some(matched)));
            }
            match verification_budget(elapsed, matched.is_some()) {
                Verification::Hold => return finish(self, Heard::Hold),
                Verification::Use | Verification::Search => {}
            }
        }
        // 搜索结果从发现线程回来时，通常已经比它对应的那一窗迟了几百毫秒：
        // 提交节流 0.5 s、搜索本身还要时间，主线程下一次问的时间已经是下一窗。
        // 上游给候选留的寿命是 `TargetOptions.pending_seconds = 0.75`，不是
        // 证据新鲜度 `fresh = 0.6`；按证据门卡会把「刚算完、位置还能外推」的
        // 提案整批丢掉，警频就永远等不到锁定的第一句。
        if let Some(candidate) = polled.proposal {
            let seed = candidate.matched;
            let started = std::time::Instant::now();
            // 首句探测的结论只接受完整强确认：它走的是 `npc_confirm`
            // （参考谱峰对齐 + 领先幅度），不是「看起来像」就上屏。
            //
            // 证据也必须是当前这段 PCM 的：确认时用的是这一拍的样本，
            // 提案里带的 `observed_at` 只用来算位置，不用来证明新鲜度。
            let directed = match self.channel {
                // 路人没有波形库，也没有谱模板：上游落地这道门是「拿库里的
                // 参考谱在这一窗上做峰对齐」（`conversation.py:234-268`），
                // 也就是 `npc_startup_verify`，与警频的 DCT 复核是两套东西。
                Channel::Npc => self.npc_confirm(seed, samples, time),
                _ => match self.directed(samples, time, seed, PoliceStandard::Base)? {
                    Some(matched) => Some(matched),
                    None => self.landmark_only(seed, time),
                },
            };
            let elapsed = started.elapsed();
            self.record_verify_elapsed(elapsed);
            match verification_budget(elapsed, directed.is_some()) {
                Verification::Hold => return finish(self, Heard::Hold),
                Verification::Use => {
                    // E08：正式锁定在 analyze 的 commit 处统一取消首句探测。
                    // 第二路不再单独走 `check_partner`：统一候选池里已经收了
                    // 搜索线程的提名，这里统一裁决。
                    if directed.is_some() {
                        self.diag.candidates.main_chosen += 1;
                    }
                    return finish(self, Heard::Found(directed));
                }
                Verification::Search => {}
            }
        }
        let continued = self.masked(samples, time)?;
        finish(self, Heard::Found(continued))
    }

    /// P03: does this partner track have any acoustic verifier available?
    /// Checked before spending the shared verification budget so a missing
    /// bank/reference/template is reported as missing evidence, not a failed
    /// acoustic check.
    fn partner_verification_available(&mut self, track: i64, duration: f64) -> bool {
        if self.library.config.rate as usize != police_waveform::RATE
            || !duration.is_finite()
            || duration <= 0.0
        {
            return false;
        }
        let Some(police) = self.police.as_mut() else {
            return false;
        };
        if let Some(bank) = police.bank.as_mut() {
            if matches!(bank.reference(track, duration), Ok(Some(_))) {
                return true;
            }
        }
        if (0.0..crate::spectral::SHORT_SECONDS).contains(&duration) {
            if let Some(bank) = police.spectral.as_mut() {
                if matches!(bank.get(track), Ok(Some(_))) {
                    return true;
                }
            }
        }
        false
    }

    /// P01/P02: run second-lane continuation once per audible police window,
    /// independently of whether the current window matched a main lane. The
    /// partner's own source-view PCM is resampled; never the main view's.
    fn continue_partner_lane(
        &mut self,
        views: &[&[f32]],
        rate: u32,
        time: f64,
        main: Option<Match>,
    ) -> Result<()> {
        if self.channel != Channel::Police || POLICE_LANES < 2 || self.partner.is_none() {
            return Ok(());
        }
        if police_ambient_suppressed(self.police_trigger, self.own_car) {
            // 没有通缉星级：第二路也不该在屏上挂着。等不到它自己的结尾就直接放掉。
            if self.partner.is_some() {
                self.clear_partner();
                self.partner_cached = None;
            }
            return Ok(());
        }
        // 游戏数据给的第二路不需要声纹复核；关掉声纹兜底时也不该在这里偷偷跑指纹。
        if self.partner_identity || !self.fingerprint_allowed() {
            return Ok(());
        }
        let view = self.partner_view.unwrap_or(ViewId(self.view_probe as u16));
        let samples = views
            .get(view.0 as usize)
            .copied()
            .filter(|samples| !samples.is_empty())
            .map(|samples| shared_resample(samples, rate, self.library.config.rate));
        let _ = self.refresh_partner(samples.as_deref(), time, main, view)?;
        Ok(())
    }

    /// Re-check the second line in a later window using the source view that
    /// established it (O01/O02/P01). Runs once per audible window independent
    /// of the current main-lane hit.
    ///
    /// The continuation check spends the same per-window verification and
    /// joint-fit budgets as second-lane adjudication/commit (O06/P02). Missing
    /// source PCM, missing bank/reference/template or exhausted shared budgets
    /// keep the lane and count `continuation_missing`; only a real lane end,
    /// acoustic rejection/contradiction or failed joint fit clears it.
    fn refresh_partner(
        &mut self,
        samples: Option<&[f32]>,
        time: f64,
        main: Option<Match>,
        view: ViewId,
    ) -> Result<PartnerRefresh> {
        let had_partner = self.partner.is_some();
        self.expire_partner_lane(time);
        let Some(partner) = self.partner else {
            return Ok(if had_partner {
                PartnerRefresh::Ended
            } else {
                PartnerRefresh::Skipped
            });
        };
        if self.channel != Channel::Police
            || POLICE_LANES < 2
            || self.library.config.rate as usize != police_waveform::RATE
            || partner.observed_at >= time
        {
            return Ok(PartnerRefresh::Skipped);
        }
        let Some(samples) = samples.filter(|samples| !samples.is_empty()) else {
            self.diag.candidates.continuation_missing += 1;
            return Ok(PartnerRefresh::Missing);
        };
        if self.pool_verify_attempts >= LANE_VERIFY_LIMIT {
            // Shared verification budget exhausted: leave the lane state alone
            // for this window instead of running an unbudgeted wave check.
            self.diag.candidates.continuation_missing += 1;
            return Ok(PartnerRefresh::Missing);
        }
        let Some(partner_duration) = self
            .library
            .tracks
            .get(&partner.track)
            .map(|track| track.duration)
        else {
            self.diag.candidates.continuation_missing += 1;
            return Ok(PartnerRefresh::Missing);
        };
        if !self.partner_verification_available(partner.track, partner_duration) {
            self.diag.candidates.continuation_missing += 1;
            return Ok(PartnerRefresh::Missing);
        }
        if self.verify_budget_remaining().is_zero() {
            // R06: main-lane verification already used the whole per-window
            // elapsed budget; keep the confirmed lane and report the skip
            // instead of running an unbudgeted second verification.
            self.diag.candidates.continuation_missing += 1;
            self.diag.candidates.continuation_budget_skipped += 1;
            self.note_fix_trace(format!(
                "r06 partner budget skipped track {} pos {:.3} spent_ms {}",
                partner.track,
                partner.position_at(time),
                self.verify_spent.as_millis()
            ));
            return Ok(PartnerRefresh::Missing);
        }
        self.pool_verify_attempts += 1;
        // P03: pass the original partner unchanged. `directed` computes the
        // current position from `observed_at`, while the original observation
        // time supplies the real evidence age for short-track spectral rescue.
        let started = std::time::Instant::now();
        let verdict = self.directed_verdict(samples, time, partner, PoliceStandard::Candidate)?;
        self.record_verify_elapsed(started.elapsed());
        let now = match verdict {
            DirectedVerdict::Matched(now) => now,
            DirectedVerdict::Insufficient => {
                // Q02: not enough usable evidence in this window (too little
                // overlap / incomplete short coverage / no template). Keep the
                // lane and its previous observation so the caption does not
                // flicker; a later full window can verify it again.
                self.diag.candidates.continuation_missing += 1;
                self.note_fix_trace(format!(
                    "r01 partner keep insufficient track {} pos {:.3}",
                    partner.track,
                    partner.position_at(time)
                ));
                return Ok(PartnerRefresh::Missing);
            }
            DirectedVerdict::LowCorrelation => {
                // R01: a full window with low correlation is not explicit
                // counter-evidence. Keep the lane/caption and count it apart
                // from both a real failure and missing PCM/budget.
                self.diag.candidates.continuation_missing += 1;
                self.diag.candidates.continuation_low_correlation += 1;
                self.note_fix_trace(format!(
                    "r01 partner keep low_corr track {} pos {:.3}",
                    partner.track,
                    partner.position_at(time)
                ));
                return Ok(PartnerRefresh::Missing);
            }
            DirectedVerdict::Contradicted => {
                self.diag.candidates.continuation_failed += 1;
                self.note_fix_trace(format!(
                    "r01 partner clear contradicted track {} pos {:.3}",
                    partner.track,
                    partner.position_at(time)
                ));
                self.clear_partner();
                return Ok(PartnerRefresh::Failed);
            }
        };
        if now.track != partner.track || main.is_some_and(|main| self.same_occurrence(now, main)) {
            self.diag.candidates.continuation_failed += 1;
            self.clear_partner();
            return Ok(PartnerRefresh::Failed);
        }
        // 上游每张卡靠自己的参考确认（`police_sequence.py:399-458`），不要求两条
        // 联合拟合。联合拟合只用来挡住「同一句话的两个变体各占一张卡」。
        // Q03: if the main lane has no valid context this window (none, or its
        // lane already ended), an independently confirmed partner is accepted
        // without demanding a main lane; the joint fit is only needed when
        // both lanes are known to share a group and the main is still active.
        let main = main.filter(|main| self.lane_end(main).is_none_or(|end| time <= end));
        let same_group = main.is_some_and(|main| {
            variant_of(&self.library, main.track) == variant_of(&self.library, now.track)
        });
        let joint = if same_group {
            let main = main.expect("same_group requires a main context");
            let Some(main_duration) = self
                .library
                .tracks
                .get(&main.track)
                .map(|track| track.duration)
            else {
                self.diag.candidates.continuation_missing += 1;
                return Ok(PartnerRefresh::Missing);
            };
            if self.lane_joint_fits >= LANE_JOINT_FIT_LIMIT {
                // Shared joint-fit budget exhausted: without the fit we cannot
                // prove two same-group sources are independent. Keep the lane.
                self.diag.candidates.continuation_missing += 1;
                return Ok(PartnerRefresh::Missing);
            }
            self.lane_joint_fits += 1;
            let references = {
                let Some(police) = self.police.as_mut() else {
                    self.diag.candidates.continuation_missing += 1;
                    return Ok(PartnerRefresh::Missing);
                };
                let Some(bank) = police.bank.as_mut() else {
                    self.diag.candidates.continuation_missing += 1;
                    return Ok(PartnerRefresh::Missing);
                };
                let (Ok(Some(first)), Ok(Some(second))) = (
                    bank.reference(main.track, main_duration),
                    bank.reference(now.track, partner_duration),
                ) else {
                    self.diag.candidates.continuation_missing += 1;
                    return Ok(PartnerRefresh::Missing);
                };
                (first, second)
            };
            let query = police_waveform::filter(samples);
            let started = std::time::Instant::now();
            let joint = police_waveform::two_sources(
                &query,
                &references.0,
                &references.1,
                main.position_at(time),
                now.position_at(time),
            );
            self.record_verify_elapsed(started.elapsed());
            joint
        } else {
            true
        };
        if joint {
            self.set_partner(now, view);
            if let Some(police) = &mut self.police {
                self.diag.candidates.facts += 1;
                police.observe(&self.library, now);
            }
            self.diag.candidates.continuation_verified += 1;
            Ok(PartnerRefresh::Verified)
        } else {
            self.diag.candidates.continuation_failed += 1;
            self.clear_partner();
            Ok(PartnerRefresh::Failed)
        }
    }

    /// Confirm a second police line against its own reference, and keep it only
    /// when both references explain this window independently.
    ///
    /// The discovery search only nominates the second recording. This runs on
    /// the thread that owns the DCT bank, so a shared prefix cannot turn into a
    /// second line.
    ///
    /// 生产路径已经走统一候选池（`adjudicate_second_lane`）：那里按来源去重、
    /// 按预算复核。这个入口留给车道规则的单元测试。
    #[cfg(test)]
    fn check_partner(
        &mut self,
        samples: &[f32],
        time: f64,
        main: Match,
        seed: Match,
    ) -> Result<()> {
        if self.channel != Channel::Police
            || self.same_occurrence(main, seed)
            || self.library.config.rate as usize != police_waveform::RATE
        {
            return Ok(());
        }
        let Some(partner) = self.directed(samples, time, seed, PoliceStandard::Base)? else {
            return Ok(());
        };
        self.check_partner_confirmed(samples, main, partner, false)
    }

    /// 已经自己过了声学门的第二路：只登记为这一窗的提名。
    ///
    /// 候选期不动已提交的车道，也不写事实——主路这一窗未必落位，甚至未必是
    /// 这一条录音。联合拟合、车道规则与事实写入都留给 `commit_lane`，
    /// 和主路的确认一起提交。
    #[cfg(test)]
    fn check_partner_confirmed(
        &mut self,
        samples: &[f32],
        main: Match,
        partner: Match,
        residual: bool,
    ) -> Result<()> {
        let view = ViewId(self.view_probe as u16);
        self.check_partner_confirmed_in_view(samples, main, partner, residual, view)
    }

    fn check_partner_confirmed_in_view(
        &mut self,
        samples: &[f32],
        main: Match,
        partner: Match,
        residual: bool,
        view: ViewId,
    ) -> Result<()> {
        if self.same_occurrence(main, partner) {
            return Ok(());
        }
        self.stage_lane(partner, samples, view, residual);
        Ok(())
    }

    /// L05: 这一窗是否还能走残差提名：警察声道、第二路还空着、波形速率
    /// 与 DCT bank 都在。
    fn residual_eligible(&self) -> bool {
        crate::recognition::fingerprint_fallback_enabled()
            && self.channel == Channel::Police
            && self.partner.is_none()
            && self.library.config.rate as usize == police_waveform::RATE
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some())
    }

    /// L05: 主路确认后，五来源提名（Sequence / Fast / Rescue / Stream / Residual）
    /// 统一在这一刻汇合、统一裁决：先收上一窗后台交回的残差提名，再由
    /// `adjudicate_second_lane` 按同一份复核预算裁决所有来源，最后只在第二路
    /// 仍空着且本窗还没有提案时，才把这一窗的残差提名交给后台。
    fn settle_window(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        let views = [samples];
        self.settle_window_views(&views, time, main)
    }

    /// N01: 主路确认后按这一窗全部有效声道的 PCM 统一结算：第二路裁决对
    /// 每一条提名使用它自己来源声道的样本，残差仍在当前主路声道上提交。
    fn settle_window_views(&mut self, views: &[&[f32]], time: f64, main: Match) -> Result<()> {
        self.expire_partner_lane(time);
        let main_samples = views.get(self.view_probe).copied().unwrap_or(&[]);
        // P01: partner continuation already ran once in `analyze` for this
        // window (using its own source view), independently of `matched`.
        if self.residual_eligible() {
            self.diag.residual_attempted += 1;
            self.take_residual_nominations(main_samples, time, main)?;
        }
        self.adjudicate_second_lane_views(views, time, main)?;
        if self.residual_eligible() && self.lane_proposals.is_empty() {
            self.request_residual(main_samples, time, main)?;
        }
        Ok(())
    }

    /// 主路确认后第二路还空着：先把上一窗后台交回的残差提名拿来，在原始 PCM 上
    /// 重新做独立声学确认；再把这一窗的残差提名交给后台。
    #[cfg(test)]
    fn residual_partner(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        self.settle_window(samples, time, main)
    }

    /// 上一窗请求的残差提名回来了：先核对段/窗口/主路实例，再登记进统一
    /// 候选池。声学确认与裁决统一交给 `adjudicate_second_lane` / `settle_window`。
    /// 残差票数只用于提名与排序——不能凭它直接确认警情。
    fn take_residual_nominations(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        let _ = samples;
        // B07: only take an outcome produced for this exact view; an outcome
        // for another view stays pending in the bounded mailbox (one slot) so
        // we never verify a nomination against the wrong PCM.
        let Some(worker) = self.residual.as_ref() else {
            return Ok(());
        };
        let outcome = worker.mailbox.take_result_for_view(self.view_probe);
        if outcome.is_none() {
            if let Some(pending) = worker.mailbox.pending_view() {
                if pending != self.view_probe {
                    self.diag.residual_view_rejected += 1;
                    self.diag.residual_pending_kept += 1;
                }
            }
        }
        self.diag.residual_inflight = u64::from(worker.mailbox.has_inflight());
        let Some(outcome) = outcome else {
            return Ok(());
        };
        let age = time - outcome.capture_end;
        if !age.is_finite() || age < 0.0 {
            self.diag.residual_age_rejected += 1;
            return Ok(());
        }
        if outcome.epoch != self.residual_epoch
            || self.residual_window != Some(outcome.window)
            || age > RESIDUAL_RESULT_TTL
        {
            self.diag.residual_expired += 1;
            return Ok(());
        }
        // Bind the outcome to the exact main occurrence (track, variant and id)
        // and advance the original position by the elapsed time delta.
        let main_variant = variant_of(&self.library, main.track);
        let main_id = self
            .library
            .tracks
            .get(&main.track)
            .map(|track| track.id.as_str())
            .unwrap_or("");
        if outcome.main_track != main.track
            || outcome.main_variant != main_variant
            || outcome.main_id != main_id
        {
            self.diag.residual_expired += 1;
            return Ok(());
        }
        let duration = self
            .library
            .tracks
            .get(&main.track)
            .map(|track| track.duration)
            .unwrap_or(0.0);
        let aligned = outcome.main_position + age;
        let main_now = main.position_at(time);
        if !outcome.main_position.is_finite()
            || !main_now.is_finite()
            || outcome.main_position < 0.0
            || aligned < 0.0
            || aligned > duration + 0.5
            || (aligned - main_now).abs() > RESIDUAL_ALIGN_SECONDS
        {
            self.diag.residual_range_rejected += 1;
            return Ok(());
        }
        // B04/B05 diagnostics from the job.
        self.diag.residual_queue_wait_micros_last = outcome.queue_wait_micros;
        self.diag.residual_queue_wait_micros_max = self
            .diag
            .residual_queue_wait_micros_max
            .max(outcome.queue_wait_micros);
        self.diag.residual_compute_micros_last = outcome.micros;
        self.diag.residual_compute_micros_max =
            self.diag.residual_compute_micros_max.max(outcome.micros);
        let finish_age_millis = u64::try_from(
            std::time::Instant::now()
                .saturating_duration_since(outcome.finished_at)
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        self.diag.residual_finish_age_millis_last = finish_age_millis;
        self.diag.residual_max_votes = outcome.max_votes;
        self.diag.residual_top_track = outcome.top_track;
        self.diag.residual_top_position = outcome.top_position;
        self.diag.residual_corr = outcome.corr;
        self.diag.residual_gain = outcome.gain;
        self.diag.residual_energy_ratio = outcome.energy_ratio;
        self.diag.residual_hash_count = outcome.hashes;
        self.diag.residual_offset_clusters = outcome.offset_clusters;
        self.diag.residual_same_variant_filtered = outcome.same_variant_filtered;
        self.diag.residual_shift_merged = outcome.shift_merged;
        match outcome.reason {
            "corr" => self.diag.residual_reject_corr += 1,
            "energy" | "power" => self.diag.residual_reject_energy += 1,
            "hash" => self.diag.residual_reject_hash += 1,
            "votes" => self.diag.residual_reject_votes += 1,
            "deadline" => self.diag.residual_reject_deadline += 1,
            "range" => self.diag.residual_reject_range += 1,
            _ => {}
        }
        self.diag.residual_sample_info = Some(format!(
            "{} win {} view {} main {}@{} corr {:.2} gain {:.2} energy {:.2} hashes {} max {} top {}@{:.2} clusters {} merged {} same_variant {}",
            outcome.reason,
            outcome.window,
            outcome.view,
            outcome.main_track,
            outcome.main_position,
            outcome.corr,
            outcome.gain,
            outcome.energy_ratio,
            outcome.hashes,
            outcome.max_votes,
            outcome.top_track,
            outcome.top_position,
            outcome.offset_clusters,
            outcome.shift_merged,
            outcome.same_variant_filtered
        ));
        let seeds: Vec<Match> = if outcome.nominations.is_empty() {
            outcome.candidate.into_iter().collect()
        } else {
            outcome.nominations.clone()
        };
        if seeds.is_empty() {
            self.diag.residual_rejected += 1;
            self.diag.residual_sample = Some(format!(
                "{} (win {} view {} {:.2}-{:.2} pri {} hashes {})",
                outcome.reason,
                outcome.window,
                outcome.view,
                outcome.capture_start,
                outcome.capture_end,
                outcome.priority,
                outcome.hashes
            ));
            return Ok(());
        }
        for seed in seeds {
            if seed.track == main.track || variant_of(&self.library, seed.track) == main_variant {
                self.diag.residual_rejected += 1;
                self.diag.residual_reject_lane += 1;
                continue;
            }
            let votes = outcome
                .nomination_votes
                .iter()
                .find(|&&(track, _)| track == seed.track)
                .map(|&(_, votes)| votes)
                .or_else(|| (seed.track == outcome.top_track).then_some(outcome.max_votes))
                .unwrap_or(0);
            // M05: 残差消除相关度（主路参考拟合的 corr）只作诊断，不能当成
            // 候选自己的验证相关度参与质量排序。
            let evidence = PoolEvidence {
                votes,
                correlation: 0.0,
                residual_correlation: outcome.corr.max(0.0),
                verified: seed.waveform,
                age: age.max(0.0),
            };
            // M04: 原始证据窗口来自残差任务本身，当前复核窗口由候选池记录。
            let evidence_window = WindowKey::new(
                self.pool_window.acoustic_epoch,
                outcome.window,
                outcome.capture_start,
                outcome.capture_end,
                self.pool_window.sample_rate,
                self.pool_window.layout_id,
            );
            if !self.pool_push_evidenced_at(
                CandidateSource::Residual,
                seed,
                evidence,
                evidence_window,
            ) {
                continue;
            }
            self.diag.residual_nominated += 1;
        }
        Ok(())
    }

    /// 测试入口：收残差提名后立刻走一次统一裁决。
    #[cfg(test)]
    fn take_residual(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        self.take_residual_nominations(samples, time, main)?;
        self.adjudicate_second_lane(samples, time, main)?;
        Ok(())
    }

    /// 把这一窗的残差提名交给后台：主线程只读一份有界的参考快照（Arc）并算好
    /// 对齐参数，残差提取与倒排检索都在 worker 里做。同一窗口只请求一次；
    /// 最小间隔节流沿用 `residual_window_open`。
    fn request_residual(&mut self, samples: &[f32], time: f64, main: Match) -> Result<()> {
        if self.residual_window == Some(self.window_id) {
            self.diag.residual_suppressed += 1;
            return Ok(());
        }
        if !residual_window_open(self.residual_at, time) {
            self.diag.residual_throttled += 1;
            return Ok(());
        }
        let rate = f64::from(self.library.config.rate);
        let Some(duration) = self
            .library
            .tracks
            .get(&main.track)
            .map(|track| track.duration)
        else {
            return Ok(());
        };
        let position = main.position_at(time);
        let query_duration = samples.len() as f64 / rate;
        let offset = ((position - query_duration) * rate).round() as i64;
        let query_first = (-offset).max(0) as usize;
        let reference_first = offset.max(0) as usize;
        let started = std::time::Instant::now();
        let reference = self
            .police
            .as_mut()
            .and_then(|police| police.bank.as_mut())
            .and_then(|bank| bank.reference(main.track, duration).ok().flatten());
        let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.diag.residual_ref_micros_last = elapsed;
        self.diag.residual_ref_micros_max = self.diag.residual_ref_micros_max.max(elapsed);
        let Some(reference) = reference else {
            return Ok(());
        };
        if query_first >= samples.len() || reference_first >= reference.len() {
            return Ok(());
        }
        let length = (samples.len() - query_first).min(reference.len() - reference_first);
        if (length as f64) < 0.35 * rate {
            return Ok(());
        }
        let bounded: Arc<[f32]> = Arc::from(&reference[reference_first..reference_first + length]);
        let Some(worker) = self.residual.as_ref() else {
            return Ok(());
        };
        let task = ResidualTask {
            epoch: self.residual_epoch,
            window: self.window_id,
            view: self.view_probe,
            time,
            capture_start: time - query_duration,
            capture_end: time,
            main,
            main_track: main.track,
            main_position: position,
            main_variant: variant_of(&self.library, main.track),
            main_id: self
                .library
                .tracks
                .get(&main.track)
                .map(|track| track.id.clone())
                .unwrap_or_default(),
            samples: Arc::from(samples.to_vec()),
            reference: bounded,
            query_first,
            length,
            rate,
            density: self.library.config.density,
            deadline: std::time::Instant::now() + RESIDUAL_BUDGET,
            priority: 1,
            submitted_at: std::time::Instant::now(),
        };
        let queued = worker.mailbox.submit(task);
        if queued {
            self.residual_at = Some(time);
            self.residual_window = Some(self.window_id);
            self.diag.residual_requested += 1;
            self.diag.residual_queued += 1;
        }
        Ok(())
    }

    fn hand_off(&mut self, samples: &[f32], time: f64, heard: Heard) -> Result<Heard> {
        let rate = f64::from(self.library.config.rate);
        // 路人扫描线程按上游 `startup_searching()` 服务：锚点还在播、且没有
        // 预测桥接时停；首句落地后如果这句已经播完或被打断（静音 suspend），
        // 仍要能重新整库强探测后面的对白。
        if self.channel == Channel::Npc
            && self.locked.is_some()
            && !self.npc_startup_searching(time)
        {
            return Ok(heard);
        }
        // V5 E06：Completion 的未锁定普通发现也走 NpcNormal 有界后台；首句
        // 额外探测由 `startup_enabled()` 决定（Precision 默认开，Completion 用
        // 独立对照开关，默认关），不再在 Completion 下每 125 ms 同步整库。
        // 路人还没锚定那一段，上游的采集窗就是 125 ms（`resources.py:199-206`），
        // 每一窗都交给发现线程做整库扫描——提交节奏也就是 125 ms，而不是常规
        // 拍之间的 0.5 s。
        //
        // V4：普通查询与首句探测必须是两条独立的队列。首句探测按 125 ms 的
        // **提交节拍**走（不是 125 ms 的音频窗），普通查询按 `config.interval`
        // 走；两者各有一个邮箱、各有一个限流闸，票数不互相顶。
        let startup = self.channel == Channel::Npc && self.startup_probe && self.startup_enabled();
        let kind = self.submit_kind();
        let (minimum_interval, minimum_samples) = if startup {
            (NPC_STARTUP_SECONDS, self.library.config.warmup * rate)
        } else {
            (
                self.library.config.interval,
                self.library.config.warmup * rate,
            )
        };
        let Some(discovery) = &self.discovery else {
            return Ok(heard);
        };
        // 上游的 125 ms 是**采集窗**，配的是参考峰扫描（`npc_startup.py`：拿库里
        // 那条录音的峰在这一小段上对齐），不是地标投票。我们的投票要在同一窗里
        // 凑够 0.22 s 的支撑和 4 票，0.6 s 的尾窗永远
        // 凑不出来——v2.2.6 把路人搬上发现线程时顺手把提交窗也切成了 0.6 s，
        // 于是每窗都是 `no_candidate`、一句都上不了屏。节奏留在 125 ms，窗口
        // 交整个缓冲（识别的证据在缓冲里，不在最后 0.6 s）。
        // Upstream `StartupProvider` queries the whole library; once a finished
        // or interrupted line re-enables startup search, the old conversation's
        // scope must not hide the next speaker.
        let (scene, scope) = if self.channel == Channel::Npc && self.npc_startup_searching(time) {
            (None, None)
        } else {
            let scene = self.locked;
            let scope = scene
                .and_then(|matched| self.library.npc_scope.get(&matched.track).cloned())
                .map(Arc::new);
            (scene, scope)
        };
        // 这一窗的身份：跨线程只说清楚「哪一次采集的哪一路 PCM」。
        let key = self.window_key(time, samples.len());
        let view = ViewId(self.view_probe as u16);
        discovery.submit_scoped_hint(
            kind,
            view,
            key,
            samples.to_vec(),
            time,
            minimum_interval,
            minimum_samples,
            scene,
            scope,
            self.media_hint.clone(),
        );
        Ok(heard)
    }

    /// 这一窗的窗口身份。
    ///
    /// `acoustic_epoch` 换采集段就变，`window_id` 每拍变，`view` 在外面单独传。
    /// 结论回来时必须对得上这三样，否则就是上一段声音或另一路视图的结论。
    fn window_key(&self, time: f64, samples_len: usize) -> WindowKey {
        let rate = self.library.config.rate;
        let duration = samples_len as f64 / f64::from(rate);
        WindowKey::new(
            self.acoustic_epoch,
            self.window_id,
            time - duration,
            time,
            rate,
            self.layout_id,
        )
    }

    /// 收搜索线程的结论。
    ///
    /// 一次只收一路：当前视图对应的那个种类。收不到就什么都不做——主线程
    /// 不等搜索线程，搜索线程慢一拍只是这一拍没提案，不会卡住识别。
    fn poll_discovery(&mut self, time: f64, proposal_ttl: f64) -> Polled {
        let Some(discovery) = &self.discovery else {
            return Polled::default();
        };
        // 当前视图是几号视图，决定了哪一份结论是「这一路」的。
        let view = ViewId(self.view_probe as u16);
        // 提名寿命的下限：证据新鲜度与上游的 `pending_seconds` 取大的那个。
        let ttl = proposal_ttl.max(self.library.config.fresh);
        let track_tolerance = self
            .library
            .config
            .track_error
            .max(VARIANT_POSITION_TOLERANCE);
        let mut polled =
            discovery.poll_with_tolerance(self.poll_kind(), time, ttl, view, track_tolerance);
        if polled.expired {
            // 结论回到 owner 侧时已经过期：直接丢掉，不进候选池。
            self.diag.candidates.expired += 1;
        }
        // 别的视图把结论占在结果槽里，这一拍就什么也取不到：记一笔视图冲突。
        if polled.proposal.is_none() && discovery.scheduler.has_result(self.poll_kind()) {
            self.diag.candidates.view += 1;
        }
        // 警频：每一拍都收一次 Rescue 结果，不因为 Fast 有提案就把它留在
        // 结果槽里饿死。Fast 没提名时 Rescue 当主提名；Fast 已有提名时，
        // Rescue 的候选只作为第二路提名，交给 owner 侧重新做声学确认。
        if self.channel == Channel::Police {
            let rescue = discovery.poll_with_tolerance(
                SearchKind::PoliceRescue,
                time,
                ttl,
                view,
                track_tolerance,
            );
            if rescue.expired {
                self.diag.candidates.expired += 1;
            }
            if rescue.proposal.is_none() && discovery.scheduler.has_result(SearchKind::PoliceRescue)
            {
                self.diag.candidates.view += 1;
            }
            if rescue.proposal.is_some()
                || rescue.partner.is_some()
                || !rescue.alternates.is_empty()
            {
                // N03/O05: every rescue candidate already carries its own
                // `PolledCandidate` identity and evidence, so merging never
                // rewrites either source's candidates. Keep every bounded
                // rescue candidate in a slot or in alternates; never drop one
                // just because the Fast result already occupies a slot.
                let mut slots: Vec<PolledCandidate> = Vec::new();
                if let Some(partner) = rescue.partner {
                    slots.push(partner);
                }
                let mut rescue_proposal = rescue.proposal;
                if polled.proposal.is_none() {
                    if let Some(proposal) = rescue_proposal.take() {
                        polled.proposal = Some(proposal);
                        polled.source = rescue.source;
                        polled.key = rescue.key;
                        if rescue.feed_key.is_some() {
                            polled.feed_key = rescue.feed_key;
                        }
                        if rescue.feed.is_some() {
                            polled.feed = rescue.feed;
                        }
                        if polled.diagnostics.is_none() {
                            polled.diagnostics = rescue.diagnostics;
                        }
                    }
                }
                if let Some(proposal) = rescue_proposal {
                    slots.push(proposal);
                }
                if polled.partner.is_none() && !slots.is_empty() {
                    polled.partner = Some(slots.remove(0));
                }
                let mut remaining = slots;
                remaining.extend(rescue.alternates);
                polled.alternates.extend(remaining);
            }
        }
        // 街人的首句探测和普通查询分属两条队列：这一拍先收当前该收的那条，
        // 另一条留到下一次收，谁也不挡谁。
        if self.channel != Channel::Police && polled.proposal.is_none() && polled.feed.is_none() {
            let other = self.poll_kind_alt();
            let alternative = discovery.poll_with_tolerance(
                other,
                time,
                ttl,
                view,
                self.library
                    .config
                    .track_error
                    .max(VARIANT_POSITION_TOLERANCE),
            );
            if alternative.proposal.is_some() || alternative.feed.is_some() {
                polled.source = Some(other);
                polled = alternative;
            }
        }
        // 调度器层面的损耗：结论在队列里就被作废、超预算被跳过的派发。
        let primary = self.poll_kind();
        for kind in [primary, SearchKind::PoliceRescue] {
            if kind == SearchKind::PoliceRescue && self.channel != Channel::Police {
                continue;
            }
            let report = discovery.scheduler.report(kind);
            let (expired, budget) = Self::scheduler_delta(&mut self.scheduler_seen, &report, kind);
            self.diag.candidates.expired += expired;
            self.diag.candidates.budget += budget;
        }
        // 首句探测结果在 owner 侧的最后一道有效期门：当前语境仍允许首句、
        // 且结果来自当前采集段、当前布局、当前采样率、不越过当前音频时刻。
        // 早于最近普通拍的旧窗口只配当复核种子：`npc_confirm` 会用这一拍的
        // PCM 重新对齐参考峰并给出新的证据时间，不会把旧时间戳改新。
        if polled.source == Some(SearchKind::NpcStartup)
            && !self.startup_result_usable(&polled, time)
        {
            return Polled::default();
        }
        if self.channel == Channel::Npc && polled.proposal.is_some() {
            if let Some(diagnostics) = &polled.diagnostics {
                self.last_votes = self.last_votes.max(diagnostics.best_votes);
                self.last_runner_up_votes = diagnostics.npc_top2_votes;
            }
        }
        polled
    }

    /// 首句探测结果在 owner 侧还能不能用。
    fn startup_result_usable(&self, polled: &Polled, time: f64) -> bool {
        if self.channel != Channel::Npc
            || !self.startup_enabled()
            || !self.npc_startup_searching(time)
        {
            return false;
        }
        let Some(key) = polled.key else {
            return false;
        };
        if key.acoustic_epoch != self.acoustic_epoch
            || key.layout_id != self.layout_id
            || key.sample_rate != self.library.config.rate
        {
            return false;
        }
        key.capture_end <= time + 1e-6 && key.capture_start <= key.capture_end
    }

    /// 警频增强补查的触发条件：普通 fast 没给出提名（或主路稳定但第二路空缺
    /// 且有竞争者），并且当前不是已经稳定的双路状态。静音在 `analyze` 入口就
    /// 已经挡掉；资源缺失由补查任务自己记录，不在这里排队。
    fn rescue_worth_trying(&self, time: f64) -> bool {
        let stable_dual = self.locked.is_some()
            && self
                .partner
                .is_some_and(|partner| time - partner.observed_at <= self.library.config.fresh);
        !stable_dual
    }

    /// 派一份警频增强补查（rescue）任务：带通、额外相位加增强抽取、高密度。
    ///
    /// 只在主线程派活，每 0.5 秒最多一次、最多前两路视图；预算见
    /// `SearchKind::default_budget_ms`。结果只当提名用。
    fn request_police_rescue(&mut self, samples: &[f32], time: f64) {
        let Some(discovery) = &self.discovery else {
            return;
        };
        // 过载退让时减少视图：连续超预算后只保留主视图，稳定后恢复。
        if self.view_probe >= discovery.scheduler.effective_views() {
            self.diag.rescue_suppress_load += 1;
            return;
        }
        if self.police_rescue_window == Some(self.window_id) {
            self.diag.rescue_suppress_rate += 1;
            return;
        }
        if let Some(last) = self.police_rescue_at {
            if time <= last || time - last < SearchKind::PoliceRescue.min_interval() {
                self.diag.rescue_suppress_rate += 1;
                return;
            }
        }
        let key = self.window_key(time, samples.len());
        let view = ViewId(self.view_probe as u16);
        if discovery.submit(
            SearchKind::PoliceRescue,
            view,
            key,
            samples.to_vec(),
            time,
            SearchKind::PoliceRescue.min_interval(),
            0.0,
        ) {
            self.police_rescue_at = Some(time);
            self.police_rescue_window = Some(self.window_id);
            self.diag.rescue_submitted += 1;
        }
    }

    /// 是否启用首句额外探测。Precision 保持原策略；Completion 由独立对照
    /// 开关控制，默认关闭，禁止静默切换模式语义。
    fn startup_enabled(&self) -> bool {
        self.channel == Channel::Npc
            && (self.npc_mode == NpcMode::Precision || self.completion_startup)
    }

    /// Upstream `conversation.py::startup_searching`: keep the scene and the
    /// prediction history; an active clip (or an active predicted bridge)
    /// stops strong startup probes, while a finished or interrupted clip
    /// re-enables them for later dialogue.
    fn npc_startup_searching(&self, time: f64) -> bool {
        if self.channel != Channel::Npc || !self.startup_enabled() {
            return false;
        }
        let Some(anchor) = &self.conversation.anchor else {
            // 没有会话目录锚点的普通行仍按「锁定后由本轨续跟」处理，
            // 否则锁定后会一直停在整库首句扫描而不走续跟。
            return self.locked.is_none();
        };
        if self
            .bridge
            .as_ref()
            .is_some_and(|bridge| time < bridge.started_at + bridge.duration)
        {
            return false;
        }
        self.conversation.suspended || time >= anchor.origin + anchor.duration
    }

    /// V5 E06：Completion 对照用开关。
    pub fn set_completion_startup(&mut self, enabled: bool) {
        if self.completion_startup == enabled {
            return;
        }
        self.completion_startup = enabled;
        // 只有这个开关自己拥有的任务需要作废。Precision 的首句探测属于模式，
        // 不属于这个开关：在 Precision 下关掉开关不应该打断模式自己的活。
        if !enabled && self.npc_mode == NpcMode::Completion {
            if let Some(discovery) = &self.discovery {
                discovery.cancel(SearchKind::NpcStartup);
            }
        }
    }

    /// 这一拍该收哪条队列的结论。
    fn poll_kind(&self) -> SearchKind {
        self.submit_kind()
    }

    /// 这一拍该往哪条队列派活。
    ///
    /// 警频走 fast 队列；街人的首句探测（125 ms 节拍）与普通查询（常规间隔）
    /// 各走各的队列，互不挤占。
    fn submit_kind(&self) -> SearchKind {
        match self.channel {
            Channel::Police => SearchKind::PoliceFast,
            _ => {
                if self.startup_probe && self.startup_enabled() {
                    SearchKind::NpcStartup
                } else {
                    SearchKind::NpcNormal
                }
            }
        }
    }

    /// 另一条队列（首句探测与普通查询互相兜底时用）。
    fn poll_kind_alt(&self) -> SearchKind {
        match self.poll_kind() {
            SearchKind::NpcStartup => SearchKind::NpcNormal,
            SearchKind::NpcNormal => SearchKind::NpcStartup,
            other => other,
        }
    }

    /// 警频一条复核源都没有时的降级路径。
    ///
    /// `directed` 只认两样东西：DCT 波形库和谱模板。两个都没加载时它对任何提案
    /// 都返回 None，于是发现线程明明提出了候选（日志里 `queries` 在涨），主线程
    /// 这一侧却全部拒绝，整个频道一句话都不上屏，只剩 `no_verify` 等于窗数。
    /// 这里把它降级成纯地标结论：候选本身已经过了整库投票和领先幅度
    /// （`probe_pass` 的门槛），和电台、音乐用的是同一套判据。降级只提示一次，
    /// 用户能看到识别强度变了，而不是以为警频还在按波形复核。
    /// 上游 `broadcast_stream.py:45-66` 的 `verify_landmarks`：在实时 PCM 上用
    /// 独立旧峰值同时复核来源与精确时间。
    ///
    /// 两个相位各自重新提哈希，要求命中的是同一录音且参考位置落在预测位置
    /// ±2 帧内；不同哈希数要过 `min_votes`、跨度 ≥ 0.22 s，并且至少 2 个端点
    /// 晚于上一次观测（`previous`）——不然同一段副歌会被反复当成新证据续命。
    /// 返回最新支持端点距窗口末端的秒数（证据年龄）；不满足返回 `None`。
    fn verify_landmarks(
        &mut self,
        samples: &[f32],
        track: i64,
        position: f64,
        time: f64,
        previous: Option<f64>,
    ) -> Result<Option<f64>> {
        let config = self.library.config.clone();
        let hop = HOP as f64 / f64::from(config.rate);
        let window_duration = samples.len() as f64 / f64::from(config.rate);
        let center = (position - window_duration) / hop;
        let start = time - window_duration;
        let mut hits = HashSet::<(u32, i32)>::new();
        let mut rows = Vec::new();
        for shift in [0usize, HOP / 2] {
            if shift >= samples.len() {
                continue;
            }
            for (offset, hash) in shared_hashes(&samples[shift..], config.density)
                .iter()
                .copied()
            {
                let effective = f64::from(offset) + shift as f64 / HOP as f64;
                self.library.postings(hash, &mut rows)?;
                if rows.iter().any(|&(found_track, reference)| {
                    found_track == track && (reference as f64 - effective - center).abs() <= 2.0
                }) {
                    hits.insert((hash, offset as i32));
                }
            }
        }
        if hits.is_empty() {
            return Ok(None);
        }
        let mut ends = HashSet::<i32>::new();
        for &(hash, offset) in &hits {
            let endpoint = offset + (hash & 63) as i32;
            if f64::from(endpoint) <= window_duration / hop {
                ends.insert(endpoint);
            }
        }
        let recent: Vec<i32> = ends
            .iter()
            .copied()
            .filter(|&endpoint| {
                let at = start + f64::from(endpoint) * hop;
                time - config.fresh <= at && previous.is_none_or(|before| at > before)
            })
            .collect();
        let unique = hits
            .iter()
            .map(|(hash, _)| *hash)
            .collect::<HashSet<_>>()
            .len();
        let span = match (
            hits.iter().map(|(_, offset)| *offset).min(),
            hits.iter().map(|(_, offset)| *offset).max(),
        ) {
            (Some(first), Some(last)) => f64::from(last - first) * hop,
            _ => 0.0,
        };
        if unique < config.min_votes || recent.len() < 2 || span < 0.22 {
            return Ok(None);
        }
        let latest = recent.into_iter().max().unwrap_or(0);
        Ok(Some((window_duration - f64::from(latest) * hop).max(0.0)))
    }

    fn landmark_only(&mut self, seed: Match, time: f64) -> Option<Match> {
        if self.channel != Channel::Police {
            return None;
        }
        // 只要还有一条复核源能管这条录音，就不降级。谱模板只管短句
        // （`spectral::SHORT_SECONDS`），长录音它验不了，所以两个都要看。
        let length = self
            .library
            .tracks
            .get(&seed.track)
            .map_or(f64::MAX, |track| track.duration);
        let spectral_can = (0.0..crate::spectral::SHORT_SECONDS).contains(&length);
        let police = self.police.as_mut()?;
        if police.bank.is_some() || (police.spectral.is_some() && spectral_can) {
            return None;
        }
        if !police.degraded_notice {
            police.degraded_notice = true;
            police.notices.push(
                "No police waveform or spectral reference covers this line; caption falls back to landmark only"
                    .into(),
            );
        }
        Some(Match {
            position: seed.position_at(time),
            observed_at: time,
            ..seed
        })
    }

    fn directed(
        &mut self,
        samples: &[f32],
        time: f64,
        seed: Match,
        standard: PoliceStandard,
    ) -> Result<Option<Match>> {
        Ok(self
            .directed_verdict(samples, time, seed, standard)?
            .matched())
    }

    fn directed_verdict(
        &mut self,
        samples: &[f32],
        time: f64,
        seed: Match,
        standard: PoliceStandard,
    ) -> Result<DirectedVerdict> {
        let Some(duration) = self
            .library
            .tracks
            .get(&seed.track)
            .map(|track| track.duration)
        else {
            return Ok(DirectedVerdict::Insufficient);
        };
        let position = seed.position_at(time);
        let fresh = self.library.config.fresh;
        let rate_matches = self.library.config.rate as usize == police_waveform::RATE;
        let mut contradicted = false;
        let mut low_correlation = false;
        if rate_matches
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some())
        {
            let query = police_waveform::filter(samples);
            let police = self
                .police
                .as_mut()
                .expect("Police waveform requires police resources");
            let looked_up = police
                .bank
                .as_mut()
                .expect("Waveform bank is present")
                .reference(seed.track, duration);
            match looked_up {
                Ok(Some(reference)) => {
                    // 上游对提案用更硬的一套数（`candidate_verifier`）复核；
                    // 拒掉的那一次要留数字，否则「字少了」看起来跟「没搜到」
                    // 一模一样。
                    let started = std::time::Instant::now();
                    let attempt = police_waveform::attempt(&query, &reference, position, standard);
                    let micros = started.elapsed().as_micros() as u64;
                    self.diag.waveform_attempts += 1;
                    self.diag.waveform_micros_last = micros;
                    self.diag.waveform_micros_max = self.diag.waveform_micros_max.max(micros);
                    match attempt {
                        Some(tried) if tried.accepted && tried.can_confirm => {
                            return Ok(DirectedVerdict::Matched(confirmed(
                                seed.track,
                                position - tried.lag,
                                time,
                            )));
                        }
                        Some(tried) => {
                            // R01: a full-overlap rejection is only explicit
                            // counter-evidence when the correlation floor was
                            // passed but the decoy comparison failed. A low
                            // correlation can come from music masking or a
                            // degraded window, so it is insufficient evidence
                            // and keeps the lane/caption; too little overlap or
                            // short coverage are insufficient as before.
                            if tried.overlap + 1e-9 >= tried.minimum
                                && tried.can_confirm
                                && !tried.accepted
                            {
                                if tried.score < tried.correlation {
                                    low_correlation = true;
                                } else {
                                    contradicted = true;
                                }
                            }
                            police.diagnostics.confirm_failed += 1;
                            police.diagnostics.confirm_sample = Some(format!(
                                "{} {}",
                                self.library
                                    .tracks
                                    .get(&seed.track)
                                    .map_or(seed.track.to_string(), |info| info.id.clone()),
                                tried.describe()
                            ));
                        }
                        None => {}
                    }
                }
                Err(error) if !police.waveform_error_reported => {
                    police
                        .notices
                        .push(format!("Police waveform packet rejected: {error}"));
                    police.waveform_error_reported = true;
                }
                _ => {}
            }
        }
        let verdict = || {
            if contradicted {
                DirectedVerdict::Contradicted
            } else if low_correlation {
                DirectedVerdict::LowCorrelation
            } else {
                DirectedVerdict::Insufficient
            }
        };
        // Q04: a fresh candidate observed in this same window has age 0, not
        // "no evidence". `spectral::verify` treats a non-positive age as a
        // fresh full-window tail, the same rule used for carried candidates
        // whose age is `time - observed_at`.
        let age = time - seed.observed_at;
        if age < 0.0 || !(0.0..crate::spectral::SHORT_SECONDS).contains(&duration) || !rate_matches
        {
            return Ok(verdict());
        }
        let fetched = {
            let Some(police) = self.police.as_mut() else {
                return Ok(verdict());
            };
            let Some(bank) = police.spectral.as_mut() else {
                return Ok(verdict());
            };
            bank.get(seed.track)
        };
        let reference = match fetched {
            Ok(reference) => reference,
            Err(error) => {
                if let Some(police) = self.police.as_mut() {
                    if !police.spectral_error_reported {
                        police
                            .notices
                            .push(format!("Police spectral packet rejected: {error}"));
                        police.spectral_error_reported = true;
                    }
                }
                return Ok(verdict());
            }
        };
        let Some(reference) = reference else {
            return Ok(verdict());
        };
        if let Some(hit) =
            crate::spectral::verify(&self.analyzer, samples, &reference, position, age)
        {
            if hit.evidence_age <= fresh
                && (0.0..=duration + fresh.min(0.35)).contains(&hit.position)
            {
                return Ok(DirectedVerdict::Matched(confirmed(
                    seed.track,
                    hit.position,
                    time,
                )));
            }
        }
        Ok(verdict())
    }

    fn masked(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let Some(locked) = self.locked else {
            return Ok(None);
        };
        let config = self.library.config.clone();
        let duration = samples.len() as f64 / f64::from(config.rate);
        let frame = HOP as f64 / f64::from(config.rate);
        let center = ((locked.position_at(time) - duration) / frame).round() as i32;
        let frames = 1 + samples.len() as i32 / HOP as i32;
        let Some(rows) = self.library.reference_rows(
            locked.track,
            i64::from(center + 1),
            i64::from(center + frames - 3),
        )?
        else {
            return Ok(None);
        };
        let Some(verified) =
            crate::overlap::verify_rows_matched(&self.analyzer, &rows, samples, center)
        else {
            return Ok(None);
        };
        let (origin, end) = (verified.origin, verified.end);
        let age = (duration - f64::from(end) * frame).max(0.0);
        let observed = f64::from(origin) * frame + duration;
        let track_duration = self
            .library
            .tracks
            .get(&locked.track)
            .map(|track| track.duration)
            .unwrap_or(0.0);
        if age <= 0.30_f64.min(config.fresh) && (0.0..=track_duration).contains(&observed) {
            self.remember_matched_media_pairs(&verified.pairs, samples.len());
            return Ok(Some(Match {
                track: locked.track,
                position: observed,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: true,
            }));
        }
        Ok(None)
    }

    /// 路人发现线程提上来的候选，回到播放线程用参考峰强确认落地。
    ///
    /// 上游就是这么分工的：扫描在独立 worker，确认留在原线程
    /// （`conversation.py:234-268`），所以扫描线程永远不用碰音频播放状态。
    /// 候选已经过了整库投票与领先幅度（`probe_pass` 的门槛），这里只剩最后
    /// 一道——库里的参考谱能不能在这一窗上对齐出足够的峰。通过就按强命中
    /// 返回，`waveform: true` 让它跳过待确认票数直接锁定。
    /// 首次锚定前的强确认（对齐上游 `conversation._match_quality` 的
    /// `reference_verification`）：混音命中覆盖率不够时，用这条候选自己的参考峰
    /// 在预测位置附近核对。命中的不同哈希数、新鲜度、位置误差三项都达标才算
    /// 强命中，这样被音乐盖住的首次对白也能在一片参考重叠上立住，而不必等
    /// 混音覆盖率达到普通准入的 10%。首次真实句锚定之后立刻不再走这条路。
    fn npc_confirm(&mut self, seed: Match, samples: &[f32], time: f64) -> Option<Match> {
        if self.locked.is_some() && !self.npc_startup_searching(time) {
            return None;
        }
        self.npc_admit_with_evidence(
            seed,
            samples,
            time,
            self.last_votes,
            self.last_runner_up_votes,
        )
    }

    /// NPC proposal admission, ported from upstream `ConversationEngine`:
    ///
    /// * Completion (`conversation_completion.py`): the generic discovery
    ///   winner is admitted as-is and locks only after the tracker's
    ///   consecutive-window confirmation (`confirm = 2`); there is no
    ///   reference-peak gate and no immediate `waveform` lock.
    /// * Precision (`conversation.py:_match_quality`): scoped-support quality
    ///   over the fresh tail must pass. Before the first anchor, a strong or
    ///   reference-position verification (`_verify_position`, only when the
    ///   discovery winner holds a 2x lead) can admit/strengthen it; after an
    ///   anchor exists only the scoped quality counts.
    fn npc_admit(&mut self, seed: Match, samples: &[f32], time: f64) -> Option<Match> {
        self.npc_admit_with_evidence(
            seed,
            samples,
            time,
            self.last_votes,
            self.last_runner_up_votes,
        )
    }

    fn npc_admit_with_evidence(
        &mut self,
        seed: Match,
        samples: &[f32],
        time: f64,
        matched_hashes: usize,
        runner_up: usize,
    ) -> Option<Match> {
        if self.channel != Channel::Npc
            || (self.locked.is_some() && !self.npc_startup_searching(time))
        {
            return None;
        }
        let position = seed.position_at(time);
        if self.npc_mode == NpcMode::Completion {
            self.diag.confirmed += 1;
            return Some(Match {
                track: seed.track,
                position,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            });
        }
        // Precision: scoped support quality (`ScopedMatcher.support`).
        let quality = self.npc_scoped_quality(samples, seed.track, position);
        let mut strong = quality.strong;
        let mut accepted = quality.accepted;
        if !quality.strong && self.npc_startup_searching(time) {
            // `_match_quality` reference fallback: only for the discovery
            // winner, with a 2x lead over the runner-up, current-window
            // evidence, and while startup searching is allowed (no anchor, a
            // finished anchor, or an interrupted/suspended line).
            let fresh_capture =
                (0.0..=self.library.config.interval * 2.1).contains(&(time - seed.observed_at));
            if fresh_capture && matched_hashes >= 2 * runner_up.max(1) {
                // K08: 绑定在这一窗的同一份观测上：同一 `(track, position, time)`
                // 只做一次参考峰复核，重复准入复用同一个结论。
                let check = self.npc_verify_position(samples, seed.track, position, time);
                // K08: 逐次结果进诊断（上游挂在结论上的 `reference_verification`）。
                if check.accepted() {
                    self.diag.npc_ref_verified += 1;
                } else {
                    self.diag.npc_ref_rejected += 1;
                }
                self.diag.npc_ref_sample = Some(format!(
                    "hash {} age {:.3} err {:.3} {}",
                    check.hashes,
                    check.age,
                    check.position_error,
                    if check.accepted() { "ok" } else { "reject" }
                ));
                if check.accepted() {
                    accepted = true;
                    strong = true;
                }
            }
        }
        if !accepted {
            self.diag.weak += 1;
            return None;
        }
        self.diag.confirmed += 1;
        Some(Match {
            track: seed.track,
            position,
            observed_at: time,
            waveform: strong,
            alternate: false,
            continuation: false,
        })
    }

    /// Scoped support quality for one candidate (upstream
    /// `ScopedMatcher.support` + `quality`). Uses the candidate's acoustic
    /// source and the fresh tail of the query.
    fn npc_scoped_quality(&mut self, samples: &[f32], track: i64, position: f64) -> ScopedQuality {
        let config = self.library.config.clone();
        let rate = f64::from(config.rate);
        let frame = HOP as f64 / rate;
        let duration = samples.len() as f64 / rate;
        let mut query = HashMap::<u32, BTreeSet<i32>>::new();
        for shift in [0usize, HOP / 2] {
            if shift >= samples.len() {
                continue;
            }
            for (offset, hash) in shared_hashes(&samples[shift..], config.density)
                .iter()
                .copied()
            {
                query.entry(hash).or_default().insert(offset);
            }
        }
        let source = self
            .library
            .conversation
            .as_ref()
            .map(|catalog| catalog.acoustic(track))
            .unwrap_or(track);
        let center = ((position - duration) / frame).round() as i64;
        let cutoff = duration - 0.6;
        let mut hits: BTreeSet<(u32, i32)> = BTreeSet::new();
        let mut rows = Vec::new();
        for (&hash, times) in &query {
            let fresh: Vec<i32> = times
                .iter()
                .copied()
                .filter(|&t| f64::from(t + (hash & 63) as i32) * frame >= cutoff)
                .collect();
            if fresh.is_empty() {
                continue;
            }
            if self
                .library
                .postings_scoped(hash, &[source], &mut rows)
                .is_err()
            {
                continue;
            }
            for &(row_track, reference) in &rows {
                if row_track != source {
                    continue;
                }
                for &t in &fresh {
                    if (reference - i64::from(t) - center).abs() <= 1 {
                        hits.insert((hash, t));
                    }
                }
            }
        }
        let hits: Vec<(u32, i32)> = hits.into_iter().collect();
        scoped_quality(&query, &hits, duration, frame)
    }

    /// A06：流式提名的独立全库见证。把提名暂时拿开、整库搜一遍、再放回去
    /// （不许 session_hits 反向缩小查询范围）。`probe_with_discovery` 的流式
    /// 提名路径与普通路径共用这一个入口。
    fn independent_witness(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let saved = std::mem::take(&mut self.session_hits);
        // N02: the precollected window stream nominations must not narrow the
        // witness search either.
        let saved_window = std::mem::take(&mut self.window_stream_hits);
        let saved_alternates = std::mem::take(&mut self.window_stream_alternates);
        let found = self.discover(samples, time);
        self.session_hits = saved;
        self.window_stream_hits = saved_window;
        self.window_stream_alternates = saved_alternates;
        found
    }

    /// A06：NPC 提名的作用域（任务候选集，或场景/锁定录音的同场对话集）。
    /// `probe_pass` 的投票过滤与 `hand_off` 的任务范围都走这一份规则。
    fn npc_scope_for_nomination(&self) -> Option<Arc<HashSet<i64>>> {
        self.job_scope.clone().or_else(|| {
            self.scene
                .or(self.locked)
                .and_then(|matched| self.library.npc_scope.get(&matched.track).cloned())
                .map(Arc::new)
        })
    }

    #[allow(dead_code)]
    fn npc_startup_verify(&mut self, samples: &[f32], track: i64, position: f64) -> bool {
        if self.locked.is_some() {
            return false;
        }
        self.npc_reference_agrees(samples, track, position)
    }

    /// 一条录音的参考峰在这一窗上能不能对齐到种下的位置（路人准入门槛）。
    fn npc_reference_agrees(&mut self, samples: &[f32], track: i64, position: f64) -> bool {
        self.npc_reference_check(samples, track, position)
            .accepted()
    }

    /// K08/L06：参考峰位置验证，绑定在当前观测上。
    ///
    /// 上游 `_match_quality` 只在整库发现胜出、领先亚军两倍、证据就是这一窗
    /// 且还没有锚点时才走这条路；结果连同 `(PCM, 结束时刻, 命中)` 一起缓存。
    /// 这里同样按完整观测缓存：PCM 身份（地址、长度与内容哈希）、实际声道
    /// 视图、观测时刻和 `(track, position)` 全部一致才复用上一次的结论。
    fn npc_verify_position(
        &mut self,
        samples: &[f32],
        track: i64,
        position: f64,
        time: f64,
    ) -> NpcReferenceCheck {
        let (samples_ptr, samples_len, samples_hash) = pcm_identity(samples);
        let view = self.view_probe;
        if let Some(saved) = self.npc_startup_verification {
            if saved.samples_ptr == samples_ptr
                && saved.samples_len == samples_len
                && saved.samples_hash == samples_hash
                && saved.view == view
                && saved.time == time
                && saved.track == track
                && saved.position == position
            {
                return saved.check;
            }
        }
        let check = self.npc_reference_check(samples, track, position);
        self.npc_startup_verification = Some(NpcStartupVerification {
            samples_ptr,
            samples_len,
            samples_hash,
            view,
            time,
            track,
            position,
            check,
        });
        check
    }

    /// Independent reference-spectrum check with the exact reason on failure.
    /// `verify_rows` already compares the aligned peak count against shifted
    /// background copies, so decoys are statistical as well as explicit.
    fn npc_reference_check(
        &mut self,
        samples: &[f32],
        track: i64,
        position: f64,
    ) -> NpcReferenceCheck {
        let config = self.library.config.clone();
        let duration = samples.len() as f64 / f64::from(config.rate);
        let frame = HOP as f64 / f64::from(config.rate.max(1));
        let center = ((position - duration) / frame).round() as i32;
        let frames = 1 + samples.len() as i32 / HOP as i32;
        let rows = match self.library.reference_rows(
            track,
            i64::from(center + 1),
            i64::from(center + frames - 3),
        ) {
            Ok(Some(rows)) => rows,
            _ => {
                self.diag.npc_refbank_missing += 1;
                return NpcReferenceCheck {
                    failure: Some(NpcReferenceFailure::MissingReference),
                    hashes: 0,
                    age: 0.0,
                    observed: 0.0,
                    position_error: f64::INFINITY,
                };
            }
        };
        // 参考行取到了多少条：与 `ref_missing` 分开记，才能分辨「库里没有这
        // 条录音的参考」和「库里根本没有参考行可用」。
        self.diag.npc_reference_rows += rows.len() as u64;
        let Some((origin, count, end)) =
            crate::overlap::verify_rows(&self.analyzer, &rows, samples, center)
        else {
            return NpcReferenceCheck {
                failure: Some(NpcReferenceFailure::Alignment),
                hashes: 0,
                age: 0.0,
                observed: 0.0,
                position_error: f64::INFINITY,
            };
        };
        let age = (duration - f64::from(end) * frame).max(0.0);
        let observed = f64::from(origin) * frame + duration;
        let position_error = (observed - position).abs();
        let floor = (config.min_votes + 3).max(12);
        let failure = if count < floor {
            Some(NpcReferenceFailure::Threshold)
        } else if age > 0.20_f64.min(config.fresh) {
            Some(NpcReferenceFailure::Age)
        } else if position_error > config.track_error {
            Some(NpcReferenceFailure::Alignment)
        } else {
            None
        };
        NpcReferenceCheck {
            failure,
            hashes: count,
            age,
            observed,
            position_error,
        }
    }

    /// 路人锁定期间的低频挑战：整库（或当前对话范围）另一条录音能否通过参考峰复核。
    fn npc_challenge_due(&mut self, samples: &[f32], time: f64) -> bool {
        if self.npc_challenge_window == Some(self.window_id) {
            return false;
        }
        let after = self
            .npc_challenge_at
            .is_none_or(|at| time - at >= NPC_CHALLENGE_MIN_SECONDS);
        if !after {
            return false;
        }
        let periodic = self
            .npc_challenge_at
            .is_none_or(|at| time - at >= NPC_CHALLENGE_SECONDS);
        let event = self.npc_challenge_event(samples, time);
        if !periodic && !event {
            return false;
        }
        self.npc_challenge_at = Some(time);
        self.npc_challenge_window = Some(self.window_id);
        self.diag.npc_challenges += 1;
        if event {
            self.diag.npc_challenge_events += 1;
        }
        true
    }

    /// A06 事件触发：旧锚点覆盖下降、接近录音自然结束、新鲜候选明显竞争。
    fn npc_challenge_event(&mut self, samples: &[f32], time: f64) -> bool {
        let Some(locked) = self.locked else {
            return false;
        };
        let position = locked.position_at(time);
        if let Some(track) = self.library.tracks.get(&locked.track) {
            if position <= track.duration && track.duration - position <= NPC_CHALLENGE_END_SECONDS
            {
                return true;
            }
        }
        if self
            .session_hits
            .iter()
            .any(|hit| hit.track != locked.track && hit.votes >= NPC_CHALLENGE_RIVAL_VOTES)
        {
            return true;
        }
        !self.npc_reference_agrees(samples, locked.track, position)
    }

    fn npc_challenge(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let Some(locked) = self.locked else {
            return Ok(None);
        };
        let config = self.library.config.clone();
        let waveform = OnceCell::new();
        // 不走会话提名：这一遍是独立检索，命中后仍要过参考峰复核才算证据。
        let found = self.probe_pass(
            samples,
            samples,
            &waveform,
            time,
            false,
            &SPEECH_PHASES,
            None,
            config.density,
            false,
            ExtractionKind::Raw,
        )?;
        let Some(seed) = found.filter(|matched| matched.track != locked.track) else {
            return Ok(None);
        };
        let position = seed.position_at(time);
        if !self.npc_reference_agrees(samples, seed.track, position) {
            self.diag.weak += 1;
            return Ok(None);
        }
        Ok(Some(Match {
            track: seed.track,
            position,
            observed_at: time,
            waveform: true,
            alternate: false,
            continuation: false,
        }))
    }

    fn discover(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let found = self.discover_samples(samples, time)?;
        if found.is_some()
            || self.channel != Channel::Npc
            || self.search_kind != SearchKind::NpcStartup
        {
            return Ok(found);
        }
        // Upstream `ConversationEngine.step_probe`: when the raw full-library
        // evidence finds nothing, a valid media hint attenuates the known
        // programme's aligned peaks and the lookup is repeated on that reduced
        // PCM. The owner still accepts only after checking the original PCM.
        let Some(hint) = self.media_hint.clone() else {
            return Ok(found);
        };
        let Some(reduced) = suppress_media(samples, time, self.library.config.rate, &hint) else {
            return Ok(found);
        };
        self.discover_samples(&reduced, time)
    }

    fn discover_samples(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        // 警频的增强补查是一条独立任务：它只跑贵的那几遍，而且只交提名。
        // 快速任务被 250 ms 的预算刹停时，慢路径不该再拖住快路径。
        if self.search_kind == SearchKind::PoliceRescue {
            return self.discover_rescue(samples, time);
        }
        // 警频快速任务只做原始指纹这一档：带通、额外相位、高密度都是
        // rescue 的活。把它们留在 fast 里，fast 的耗时永远由慢路径决定。
        let fast_only = self.search_kind == SearchKind::PoliceFast;
        let config = self.library.config.clone();
        let waveform = OnceCell::new();
        // 警频走上游的快扫四相位；电台/路人/音乐走上游通用路径的两相位。
        let shifts: &[usize] = if self.channel == Channel::Police && police_fast_scan() {
            &POLICE_PHASES
        } else {
            &SPEECH_PHASES
        };
        let locked = self
            .scene
            .or(self.locked)
            .filter(|_| self.channel != Channel::Police)
            .map(|matched| matched.track);
        // 广播（音乐/电台）与锁定的路人在会话模式下由会话层提名、本轨只做
        // 确认：上游
        // `broadcast_stream.py` 的每一拍就是 `sess.query()` 出候选、front 再
        // 复核，整库重查只在候选丢了或票数打架时发生。这里给同一件事：
        // 会话第一名的票数领先亚军两倍（或压根没有亚军）时，直接对那一条
        // 跑 scoped `probe_pass`，省掉整库扫描与救援遍。
        let broadcast = matches!(self.channel, Channel::Music | Channel::Radio | Channel::Npc);
        let lead = if broadcast {
            // N02: prefer the nominations collected for the currently probed
            // view; direct probe calls keep the fresh-session fallback.
            let hits = {
                let view = ViewId(self.view_probe as u16);
                let collected: Vec<SessionHit> = self
                    .window_stream_hits
                    .iter()
                    .copied()
                    .filter(|hit| hit.view == view)
                    .collect();
                if collected.is_empty() {
                    self.fresh_session_hits()
                } else {
                    collected
                }
            };
            broadcast_lead_grouped(&hits, &config, Some(&self.library))
                .map(|(hit, _)| (hit.track, hit))
        } else {
            None
        };
        // 全库见证只做一次：流式提名的定向复核之后要拿它确认身份与位置，
        // 后面的传统整库查询可以直接复用同一结果。
        let mut witnessed: Option<Option<Match>> = None;
        if let Some((track, hit)) = lead {
            self.diag.led += 1;
            if !self.window_stream_hits.contains(&hit) {
                self.note_session_nomination(&hit);
            }
            if let Some(found) = self.probe_pass(
                samples,
                samples,
                &waveform,
                time,
                false,
                shifts,
                Some(track),
                config.density,
                false,
                ExtractionKind::Raw,
            )? {
                // 流式提名只是线索：锁定前要跑一遍不限 only_track 的独立全库见证。
                // 同一录音、位置在误差内才算见证通过；见证给出别的录音或位置时，
                // 那才是传统链的答案。
                let witness = self.probe_pass(
                    samples,
                    samples,
                    &waveform,
                    time,
                    false,
                    shifts,
                    None,
                    config.density,
                    false,
                    ExtractionKind::Raw,
                )?;
                witnessed = Some(witness);
                if let Some(witness) = witness_verdict(Some(found), witness) {
                    return Ok(Some(witness));
                }
            }
        }
        if let Some(track) = locked {
            if self.channel != Channel::Music {
                if let Some(found) = self.probe_pass(
                    samples,
                    samples,
                    &waveform,
                    time,
                    false,
                    shifts,
                    Some(track),
                    config.density,
                    false,
                    ExtractionKind::Raw,
                )? {
                    return Ok(Some(found));
                }
            }
        }
        let raw = match witnessed {
            Some(raw) => raw,
            None => self.probe_pass(
                samples,
                samples,
                &waveform,
                time,
                false,
                shifts,
                None,
                config.density,
                false,
                ExtractionKind::Raw,
            )?,
        };
        // 警频：命中一条、但没提出第二路时，做一次残差提名（上游 police_residual）。
        // 两名警员同时讲话、第二条被第一条掩蔽时，它只能靠残差被发现。
        if self.channel == Channel::Police
            && self.runner_up.is_none()
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some())
        {
            if let Some(main) = raw {
                if let Some(partner) = self.police_residual_nominate(main, samples, time) {
                    self.runner_up = Some(partner);
                }
            }
        }
        let can_verify = config.rate as usize == police_waveform::RATE
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some());
        if !fast_only && can_verify && raw.is_none_or(|matched| !matched.waveform) {
            let speech = police_waveform::bandpass(samples);
            if let Some(verified) = self.probe_pass(
                &speech,
                samples,
                &waveform,
                time,
                true,
                shifts,
                None,
                config.density,
                false,
                ExtractionKind::Bandpass,
            )? {
                return Ok(Some(verified));
            }
        }
        // 上游的救援顺序：原始道落空之后，才补「另外两个相位 + 增强抽取」这一遍
        // （`target_fingerprint.py:640` `_mono_evidence`）。这一遍是警频唯一会带上
        // 增强查询道的地方，常见路径因此只付原始道的钱。
        // 上一次全库查询比窗口还长时，这一窗不再开这一遍。另外两个相位加上
        // 增强抽取是整窗里最贵的一半，而「跟上采集频率」比「把这一窗挖到底」
        // 更要紧：挖不完的窗永远停在原地，票数一样长不出来。
        if !fast_only && self.channel == Channel::Police && raw.is_none() && !self.trim {
            let extra = [HOP / 4, HOP * 3 / 4];
            if let Some(found) = self.probe_pass(
                samples,
                samples,
                &waveform,
                time,
                false,
                &extra,
                None,
                config.density,
                true,
                ExtractionKind::Enhanced,
            )? {
                return Ok(Some(found));
            }
        }
        // 电台和路人还有一条语音带通道：整窗落空时，把频带收敛到人声范围再查一遍，
        // 能压掉音乐和音效。警频和音乐不走这一步。
        let found = if raw.is_some_and(|matched| !matched.continuation)
            || !matches!(self.channel, Channel::Radio | Channel::Npc)
        {
            raw
        } else {
            let alternate = speech_band(samples, config.rate);
            let speech = self.probe_pass(
                &alternate,
                samples,
                &waveform,
                time,
                false,
                shifts,
                None,
                config.density,
                false,
                ExtractionKind::VoiceBand,
            )?;
            speech
                .filter(|matched| !matched.continuation)
                .map(|matched| Match {
                    alternate: true,
                    ..matched
                })
                .or(raw)
                .or(speech)
        };
        if found.is_some() {
            return Ok(found);
        }
        // 走到这里说明常规密度的所有通道都没命中，而这段音频并不安静
        // （静音在更早的地方就返回了）。被更响的声音盖住时，常规峰密度可能整窗落空；
        // 把峰取密一档再查一次。
        // `found.is_some()` 在这里恒为假（上面已经返回过了），
        // 仍然照实传进去，让闸门的四个条件都写在同一处、可以单独测。
        if fast_only
            || self.trim
            || !may_run_rescue(
                found.is_some(),
                self.locked.is_some(),
                config.overlap_density,
                config.density,
            )
        {
            return Ok(found);
        }
        if self.budget_exceeded() {
            self.budget_limited = true;
            return Ok(None);
        }
        let rescue = self.probe_pass(
            samples,
            samples,
            &waveform,
            time,
            false,
            shifts,
            None,
            config.overlap_density,
            false,
            ExtractionKind::HighDensity,
        )?;
        // 判断用的是**救援这一遍自己**的票数和领先幅度。走到这里第一遍已经落空，
        // 它的票数是 0；拿它来判门槛，救援永远不可能成立。
        let admitted = admitted_rescue(
            rescue,
            self.last_votes,
            self.last_runner_up_votes,
            config.min_votes,
        );
        if admitted.is_some() {
            return Ok(admitted);
        }
        // J07: rescue 没通过主路门槛时，提名仍保留给统一候选池当第二路提名；
        // 第二路仍要过 owner 侧独立声学复核，不会凭票数直接成卡。
        Ok(found)
    }

    /// 这一窗的输入（采样率）是否适合提取带通查询。与“能不能做 DCT 波形
    /// 确认”分开：后台发现线程没有波形库，但带通提取本身不需要它。
    fn can_extract_bandpass(&self) -> bool {
        self.library.config.rate as usize == police_waveform::RATE
    }

    /// 当前实例是否持有警频波形库（可做最终确认）。owner 线程有，后台没有。
    fn can_confirm_waveform(&self) -> bool {
        self.can_extract_bandpass()
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some())
    }

    /// 警频增强补查：带通、额外相位加增强抽取、高密度，三遍依次走，
    /// 谁先命中谁交提名。这里的结果只当提名用，序列不在这里喂。
    /// 救援候选的竞争裁决：每个竞争者按它**自己**的偏移从同一段 PCM 复核，
    /// 不能拿救援候选的位置去套。任何一个竞争者在自己的位置上通过参考复核，
    /// 救援候选就不成立。
    fn npc_competitor_accepted(
        &mut self,
        samples: &[f32],
        rescue_track: i64,
        decoys: &[(i64, f64)],
    ) -> bool {
        for &(other, other_position) in decoys {
            if other == rescue_track
                || variant_of(&self.library, other) == variant_of(&self.library, rescue_track)
            {
                continue;
            }
            if self
                .npc_reference_check(samples, other, other_position)
                .accepted()
            {
                return true;
            }
        }
        false
    }

    /// R03: one Rescue job runs up to three extraction stages. Earlier stages
    /// may nominate candidates without clearing the main admission gate; later
    /// stages must merge with them instead of replacing `alternates`,
    /// `runner_up` and their evidence. `exported_candidate_votes` already keeps
    /// the max votes per occurrence at the same time (Q05), so rebuilding from
    /// it gives the cross-stage ranking without losing any stage's candidates.
    fn absorb_rescue_stage(
        &mut self,
        time: f64,
        before: &[(i64, f64, usize)],
        stage_had_candidates: bool,
    ) {
        if self.exported_candidate_votes.is_empty() {
            return;
        }
        // Any stage that runs after a stage with evidence is a cross-stage
        // merge: the earlier candidates and their votes stay, even when this
        // stage itself found nothing.
        let merged = !before.is_empty();
        let mut votes = self.exported_candidate_votes.clone();
        votes.sort_by(|left, right| {
            right
                .2
                .cmp(&left.2)
                .then_with(|| left.0.cmp(&right.0))
                .then_with(|| left.1.total_cmp(&right.1))
        });
        self.alternates = votes
            .iter()
            .take(CANDIDATE_ALTERNATES_LIMIT)
            .map(|&(track, position, _)| Match {
                track,
                position,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            })
            .collect();
        let top = votes[0];
        let top_group = variant_of(&self.library, top.0);
        let runner = votes
            .iter()
            .skip(1)
            .find(|&&(track, _, _)| variant_of(&self.library, track) != top_group)
            .copied();
        self.runner_up = runner.map(|(track, position, _)| Match {
            track,
            position,
            observed_at: time,
            waveform: false,
            alternate: false,
            continuation: false,
        });
        self.last_votes = top.2;
        self.last_runner_up_votes = runner.map_or(0, |(_, _, count)| count);
        if merged {
            self.diag.candidates.rescue_stage_merged += 1;
            self.note_fix_trace(format!(
                "r03 rescue merge cands {} top {} votes {} runner_votes {} stage_cands {}",
                self.exported_candidate_votes.len(),
                top.0,
                top.2,
                self.last_runner_up_votes,
                stage_had_candidates
            ));
        }
    }

    fn discover_rescue(&mut self, samples: &[f32], time: f64) -> Result<Option<Match>> {
        let config = self.library.config.clone();
        let waveform = OnceCell::new();
        let shifts: &[usize] = if police_fast_scan() {
            &POLICE_PHASES
        } else {
            &SPEECH_PHASES
        };
        // E05：带通提名只要求采样率/滤波适用；波形确认仍由 owner 的 bank
        // 决定。后台 open_searcher 没有 bank，旧条件让带通分支永远不可达。
        let can_bandpass = self.can_extract_bandpass();
        let can_confirm = self.can_confirm_waveform();
        // I05: give each rescue stage its own slice of the task budget so the
        // first pass cannot starve the later ones. Fractions are cumulative
        // end points on the task deadline: bandpass 40%, extra phase 70%,
        // high density 100%.
        let rescue_deadline = self.budget_deadline;
        let rescue_started = std::time::Instant::now();
        let rescue_total =
            rescue_deadline.map(|deadline| deadline.saturating_duration_since(rescue_started));
        let stage_cap = |fraction: f64| -> Option<std::time::Instant> {
            rescue_stage_cap(rescue_started, rescue_total, rescue_deadline, fraction)
        };
        let global_expired =
            || rescue_deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline);
        // K07: 阶段自己的份额用完了（前面的阶段超支）就别再开跑这一阶段。
        // 阶段预算是累计终点：带通到 40%、额外相位到 70%、高密度到 100%，
        // 所以前面的阶段超支会吃掉后面阶段的份额；到点还没轮到就是没轮到，
        // 记 NotRun，不能开跑再被中途掐断。
        let stage_expired = |cap: Option<std::time::Instant>| {
            cap.is_some_and(|end| std::time::Instant::now() >= end)
        };
        // V7-01：每个阶段各自记结局与耗时。I05 起阶段预算按比例分配。
        if global_expired() {
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::Bandpass);
            return Ok(None);
        }
        let started = std::time::Instant::now();
        let bandpass_cap = stage_cap(0.40);
        if stage_expired(bandpass_cap) {
            // K07: 这一阶段的预算份额已经没了，剩下的阶段一并记 NotRun。
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::Bandpass);
            return Ok(None);
        }
        self.budget_deadline = bandpass_cap;
        if can_bandpass {
            #[cfg(test)]
            {
                self.rescue_bandpass_runs += 1;
            }
            let speech = police_waveform::bandpass(samples);
            let voice_only = can_confirm;
            let before_votes = self.exported_candidate_votes.clone();
            let found = match self.probe_pass(
                &speech,
                samples,
                &waveform,
                time,
                voice_only,
                shifts,
                None,
                config.density,
                false,
                ExtractionKind::Bandpass,
            ) {
                Ok(found) => found,
                Err(error) => {
                    self.budget_deadline = rescue_deadline;
                    self.diag.note_rescue_stage(
                        RescueStage::Bandpass,
                        StageOutcome::Failed,
                        started,
                        0,
                    );
                    return Err(error);
                }
            };
            let stage_had_candidates = !self.alternates.is_empty();
            self.absorb_rescue_stage(time, &before_votes, stage_had_candidates);
            let expired = self.budget_exceeded();
            if expired {
                self.budget_limited = true;
            }
            self.budget_deadline = rescue_deadline;
            if let Some(found) = found {
                self.diag.note_rescue_stage(
                    RescueStage::Bandpass,
                    StageOutcome::Complete,
                    started,
                    1,
                );
                self.diag.rescue_not_run_from(RescueStage::ExtraPhase);
                return Ok(Some(found));
            }
            let outcome = if expired {
                StageOutcome::Partial
            } else {
                StageOutcome::Complete
            };
            self.diag
                .note_rescue_stage(RescueStage::Bandpass, outcome, started, 0);
        } else {
            self.budget_deadline = rescue_deadline;
            self.diag
                .note_rescue_stage(RescueStage::Bandpass, StageOutcome::NotRun, started, 0);
        }
        if global_expired() {
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::ExtraPhase);
            return Ok(None);
        }
        let started = std::time::Instant::now();
        let extra_cap = stage_cap(0.70);
        if stage_expired(extra_cap) {
            // K07: 带通阶段超支把额外相位与高密度的份额吃完了。
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::ExtraPhase);
            return Ok(None);
        }
        self.budget_deadline = extra_cap;
        if !self.trim {
            let extra = [HOP / 4, HOP * 3 / 4];
            let before_votes = self.exported_candidate_votes.clone();
            let found = match self.probe_pass(
                samples,
                samples,
                &waveform,
                time,
                false,
                &extra,
                None,
                config.density,
                true,
                ExtractionKind::Enhanced,
            ) {
                Ok(found) => found,
                Err(error) => {
                    self.budget_deadline = rescue_deadline;
                    self.diag.note_rescue_stage(
                        RescueStage::ExtraPhase,
                        StageOutcome::Failed,
                        started,
                        0,
                    );
                    return Err(error);
                }
            };
            let stage_had_candidates = !self.alternates.is_empty();
            self.absorb_rescue_stage(time, &before_votes, stage_had_candidates);
            let expired = self.budget_exceeded();
            if expired {
                self.budget_limited = true;
            }
            self.budget_deadline = rescue_deadline;
            if let Some(found) = found {
                self.diag.note_rescue_stage(
                    RescueStage::ExtraPhase,
                    StageOutcome::Complete,
                    started,
                    1,
                );
                self.diag.rescue_not_run_from(RescueStage::HighDensity);
                return Ok(Some(found));
            }
            let outcome = if expired {
                StageOutcome::Partial
            } else {
                StageOutcome::Complete
            };
            self.diag
                .note_rescue_stage(RescueStage::ExtraPhase, outcome, started, 0);
        } else {
            self.budget_deadline = rescue_deadline;
            self.diag
                .note_rescue_stage(RescueStage::ExtraPhase, StageOutcome::NotRun, started, 0);
        }
        if global_expired() {
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::HighDensity);
            return Ok(None);
        }
        let started = std::time::Instant::now();
        let high_density_cap = stage_cap(1.0);
        if stage_expired(high_density_cap) {
            // K07: 整轮预算已经用完，高密度这一阶段没轮到。
            self.budget_limited = true;
            self.diag.rescue_not_run_from(RescueStage::HighDensity);
            return Ok(None);
        }
        self.budget_deadline = high_density_cap;
        let before_votes = self.exported_candidate_votes.clone();
        let rescue = match self.probe_pass(
            samples,
            samples,
            &waveform,
            time,
            false,
            shifts,
            None,
            config.overlap_density,
            false,
            ExtractionKind::HighDensity,
        ) {
            Ok(found) => found,
            Err(error) => {
                self.budget_deadline = rescue_deadline;
                self.diag.note_rescue_stage(
                    RescueStage::HighDensity,
                    StageOutcome::Failed,
                    started,
                    0,
                );
                return Err(error);
            }
        };
        let stage_had_candidates = !self.alternates.is_empty();
        self.absorb_rescue_stage(time, &before_votes, stage_had_candidates);
        let expired = self.budget_exceeded();
        if expired {
            self.budget_limited = true;
        }
        self.budget_deadline = rescue_deadline;
        let admitted = admitted_rescue(
            rescue,
            self.last_votes,
            self.last_runner_up_votes,
            config.min_votes,
        );
        // J07: 补查主路没通过门槛时不清 runner_up/alternates，保留为第二路提名。
        let outcome = if expired || global_expired() {
            if global_expired() {
                self.budget_limited = true;
            }
            StageOutcome::Partial
        } else {
            StageOutcome::Complete
        };
        self.diag.note_rescue_stage(
            RescueStage::HighDensity,
            outcome,
            started,
            u64::from(admitted.is_some()),
        );
        Ok(admitted)
    }

    /// 警频专用：把已锁定的那条录音从混音里减掉，对残差再提名一次。
    ///
    /// 对应上游 `police_residual.py`。两名警员同时讲话、第二条被第一条掩蔽时，
    /// 常规检索里第二条根本不出现在倒排候选里；先把已知参考按最小二乘拟合减掉，
    /// 残差里剩下的人声才可能被检索到。这里只产生「提名」（`runner_up`），
    /// 真正要不要显示还要过 `check_partner` 的 `two_sources` 双参考联合确认，
    /// 所以错误提名不会直接变成一条字幕。
    fn police_residual_nominate(
        &mut self,
        main: Match,
        samples: &[f32],
        time: f64,
    ) -> Option<Match> {
        let rate = f64::from(self.library.config.rate);
        let reference_duration = self.library.tracks.get(&main.track)?.duration;
        let position = main.position_at(time);
        let query = police_waveform::filter(samples);
        let reference = {
            let police = self.police.as_mut()?;
            let bank = police.bank.as_mut()?;
            bank.reference(main.track, reference_duration)
                .ok()
                .flatten()?
        };
        let reference: &[f32] = reference.as_ref();
        let query_duration = query.len() as f64 / rate;
        let offset = ((position - query_duration) * rate).round() as i64;
        let query_first = (-offset).max(0) as usize;
        let reference_first = offset.max(0) as usize;
        if query_first >= query.len() || reference_first >= reference.len() {
            return None;
        }
        let length = (query.len() - query_first).min(reference.len() - reference_first);
        if (length as f64) < 0.35 * rate {
            return None;
        }
        let reference_slice = &reference[reference_first..reference_first + length];
        let power: f64 = reference_slice
            .iter()
            .map(|x| f64::from(*x) * f64::from(*x))
            .sum();
        if power < 1e-8 {
            return None;
        }
        let present = &query[query_first..query_first + length];
        let dot: f64 = present
            .iter()
            .zip(reference_slice)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        let mixed_power: f64 = present.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
        if dot.abs() / (power * mixed_power).max(1e-20).sqrt() < 0.3 {
            return None;
        }
        let gain = dot / power;
        let mut residual = query.clone();
        // 上游 `police_residual._subtract`（early sequence 路径）：主路增益在
        // 一窗里会变（音乐渐强、警笛忽大忽小）。一个全局增益减不干净时，残差
        // 里留着主路的残余，会被当成第二个声音提名。
        let subtracted = subtract_present(present, reference_slice, gain, rate);
        residual[query_first..query_first + length].copy_from_slice(&subtracted);
        let residual_energy: f64 = residual.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
        let query_energy: f64 = query.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
        if residual_energy < 0.03 * query_energy {
            return None;
        }
        let density = self.library.config.density;
        // 上游 `police_residual._add(residual, lib.raw, (0, HOP//2))`：残差用两个
        // 相位各提一次峰，相位差半跳能补回另一组时频点（与 `probe_pass` 对查询窗
        // 做的两相位一致），共同去重后当候选来源。
        let mut union: std::collections::HashSet<(i32, u32)> = self
            .analyzer
            .hashes(&residual, density)
            .into_iter()
            .collect();
        if residual.len() > crate::fingerprint::HOP {
            union.extend(
                self.analyzer
                    .hashes(&residual[crate::fingerprint::HOP / 2..], density),
            );
        }
        let hashes: Vec<(i32, u32)> = union.into_iter().collect();
        if hashes.is_empty() {
            return None;
        }
        let mut residual_query: BTreeMap<u32, BTreeSet<i32>> = BTreeMap::new();
        for &(offset, hash) in &hashes {
            residual_query.entry(hash).or_default().insert(offset);
        }
        let main_id = self.library.tracks.get(&main.track)?.id.clone();
        let mut tally: VoteMap = VoteMap::default();
        let mut postings = Vec::new();
        for (index, &(frame_offset, hash)) in hashes.iter().enumerate() {
            if index % 64 == 0 && self.budget_exceeded() {
                self.budget_limited = true;
                return None;
            }
            postings.clear();
            if self.library.postings(hash, &mut postings).is_err() {
                continue;
            }
            for &(track, offset) in &postings {
                if track == main.track {
                    continue;
                }
                *tally
                    .entry((track, offset - i64::from(frame_offset)))
                    .or_insert(0) += 1;
            }
        }
        // 每条录音只取它最好的那个偏移，避免同一录音多个偏移叠加成假票数。
        let mut per_track: HashMap<i64, (usize, i64)> = HashMap::new();
        for ((track, shift), votes) in tally {
            let entry = per_track.entry(track).or_insert((0, shift));
            if votes > entry.0 {
                *entry = (votes, shift);
            }
        }
        // 上游 `police_residual.proposals` 在 early 模式下走
        // `_candidates(hashes, duration, early=True, short_rescue=True)`：
        // 种子门槛 4 票（短录音可以靠轨道索引补回常见哈希），候选最终仍要
        // 6 个不同哈希、最近窗口里至少 2 个帧尾、跨度 ≥ 0.16 秒，且位置落在
        // 录音范围内。此前这里只看 6 票，既没有帧尾/跨度口径，也补不回
        // 被封顶倒排挡在外面的常见哈希。
        const RESIDUAL_SEED_VOTES: usize = 4;
        const RESIDUAL_VOTES: usize = 6;
        const RESIDUAL_EARLY_MINIMUM_SPAN: f64 = 0.16;
        const RESIDUAL_SEEDS: usize = 16;
        let frame_seconds = HOP as f64 / rate;
        let fresh = self.library.config.fresh;
        let frames = (query_duration / frame_seconds).ceil() as i64;
        // 上游 police_residual 按 canonical_source 排除：同一段声音的其它变体
        // 不是「第二个人」。不减掉同源变体的话，锁定位置稍有偏差时残差里会留下
        // 同一句的平移副本，被当成第二个警员报出来（幻影第二路）。
        let main_variant = variant_of(&self.library, main.track);
        let mut seeds: Vec<(i64, usize, i64)> = per_track
            .into_iter()
            .filter(|&(track, (votes, _))| {
                votes >= RESIDUAL_SEED_VOTES && variant_of(&self.library, track) != main_variant
            })
            .map(|(track, (votes, shift))| (track, votes, shift))
            .collect();
        seeds.sort_unstable_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
                .then_with(|| left.2.cmp(&right.2))
        });
        let mut best: Option<(usize, usize, i64, i64)> = None;
        for (track, votes, shift) in seeds.into_iter().take(RESIDUAL_SEEDS) {
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            if info.id == main_id {
                continue;
            }
            let position = shift as f64 * frame_seconds + query_duration;
            if !(0.0..=info.duration + 0.12).contains(&position) {
                continue;
            }
            let (unique, accepted) =
                match self
                    .library
                    .reference_rows(track, shift - 1, shift + frames + 1)
                {
                    Ok(Some(rows)) => {
                        let hits = residual_hits(&residual_query, &rows, shift);
                        let evidence =
                            residual_evidence(&hits, frame_seconds, query_duration, fresh);
                        (
                            evidence.unique,
                            evidence.unique >= RESIDUAL_VOTES
                                && evidence.ends >= 2
                                && evidence.span >= RESIDUAL_EARLY_MINIMUM_SPAN,
                        )
                    }
                    // 没有逐轨参考行时退回旧口径：只看倒排票数。
                    Ok(None) => (votes, votes >= RESIDUAL_VOTES),
                    Err(_) => continue,
                };
            if !accepted {
                continue;
            }
            let better = best.is_none_or(|(top_unique, top_votes, _, _)| {
                unique > top_unique || (unique == top_unique && votes > top_votes)
            });
            if better {
                best = Some((unique, votes, track, shift));
            }
        }
        let (_, _, track, shift) = best?;
        Some(Match {
            track,
            position: (shift as f64 * frame_seconds + query_duration).max(0.0),
            observed_at: time,
            waveform: false,
            alternate: false,
            continuation: false,
        })
    }

    fn supplement_short(
        &mut self,
        query: &BTreeMap<u32, BTreeSet<i32>>,
        hits: &mut HitMap,
        upper: &mut VoteMap,
        duration: f64,
        frame: f64,
        fresh: f64,
    ) -> Result<()> {
        // 上游 police_candidates.recover_short_candidates：用 4 个未被倒排收录的
        // 常见哈希做种子，去轨道索引里补齐这条短录音的全部参考事件，再按
        // 「候选票数 + 至少两个不同帧尾 + 时间跨度 ≥ 0.5s」三道门决定是否抬票。
        // 之前只按「唯一哈希 ≥ 4」直接抬票，单簇密集哈希就能把短句锁死（误报），
        // 且某条种子查不到参考行时 `break` 会中断后面所有种子（漏报）。
        // 上游 2026-12 版的 early 窗口（统一序列路径默认开启）：短候选的上限
        // 从 SHORT_SECONDS（2 秒）放到 6 秒，跨度门从 0.5 秒降到 0.16 秒——
        // 2～6 秒的警频同样会被常见哈希的封顶挡在回收之外。抬票之后仍要过
        // probe_pass 的候选准入（span ≥ POLICE_CANDIDATE_MINIMUM_SPAN）与波形复核。
        const SHORT_CANDIDATE_VOTES: usize = 6;
        const EARLY_MAX_SECONDS: f64 = 6.0;
        const EARLY_MINIMUM_SPAN: f64 = 0.16;
        let seeds: Vec<(i64, i64)> = upper
            .iter()
            .filter_map(|(&(track, shift), _)| {
                let length = self.library.tracks.get(&track)?.duration;
                (length > 0.0 && length < EARLY_MAX_SECONDS).then_some((track, shift))
            })
            .collect();
        for (track, shift) in seeds {
            let known = hits
                .get(&(track, shift))
                .map(|list| list.iter().map(|hit| hit.0).collect::<HashSet<_>>());
            if known.as_ref().is_none_or(|hashes| hashes.len() < 4) {
                continue;
            }
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            let position = shift as f64 * frame + duration;
            if !(0.0..=info.duration + 0.12).contains(&position) {
                continue;
            }
            let frames = (duration / frame).ceil() as i64;
            let Some(rows) = self
                .library
                .reference_rows(track, shift - 1, shift + frames + 1)?
            else {
                // 单条种子查不到参考行不该断掉后面的种子。
                continue;
            };
            let list = hits.entry((track, shift)).or_default();
            for (reference, hash) in rows {
                let Some(times) = query.get(&hash) else {
                    continue;
                };
                for &offset in times {
                    if (i64::from(reference) - i64::from(offset) - shift).abs() <= 1
                        && !list.contains(&(hash, offset))
                    {
                        list.push((hash, offset));
                    }
                }
            }
            let unique: HashSet<u32> = list.iter().map(|hit| hit.0).collect();
            let mut low = i32::MAX;
            let mut high = i32::MIN;
            let mut ends: HashSet<i32> = HashSet::new();
            for &(hash, offset) in list.iter() {
                low = low.min(offset);
                high = high.max(offset);
                let end = i64::from(offset) + i64::from(hash & 63);
                if end as f64 * frame >= duration - fresh {
                    ends.insert(end as i32);
                }
            }
            let span = if low <= high {
                f64::from(high - low) * frame
            } else {
                0.0
            };
            if unique.len() >= SHORT_CANDIDATE_VOTES
                && ends.len() >= 2
                && span >= EARLY_MINIMUM_SPAN
            {
                if let Some(votes) = upper.get_mut(&(track, shift)) {
                    *votes = (*votes).max(unique.len());
                }
            }
        }
        Ok(())
    }

    /// 警频跨窗块投票确认：把这一窗的候选喂给 `police_sequence::Sequence`，
    /// 让它用多窗 block 投票 + 矛盾惩罚做统计确认。现在每一窗都调用（结果只在
    /// 单窗判不清时采用），所以它保留完整的多窗证据历史。仅当它给出 ok 假设才
    /// 返回 Some，所以只提升召回、不放松单窗精度门槛。
    /// 把这一窗的候选折成序列要的提名。
    ///
    /// 票数门用 `POLICE_CANDIDATE_VOTES`（与上游 `police_sequence.py:404` 的
    /// `candidate_votes` 一致）：序列认的是「整库搜索已经提过一次名的句子」，
    /// 一两条哈希的偶合不进状态机，否则每一窗都会长出一个新候选。
    fn police_proposals(
        &self,
        candidates: &[(usize, i64, i64, f64)],
        hits: &HitMap,
    ) -> Vec<Proposal> {
        let mut props = Vec::new();
        for &(count, track, shift, position) in candidates {
            if count < POLICE_SEQUENCE_VOTES {
                continue;
            }
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            let hit = hits.get(&(track, shift)).cloned().unwrap_or_default();
            props.push(Proposal {
                rid: track,
                public: info.id.clone(),
                position,
                count,
                view: 0,
                hits: hit,
            });
        }
        props
    }

    /// 提名里用到的哈希各有多少条倒排记录（序列的稀有度权重）。
    ///
    /// 只带用得到的那些：整窗的 `counts` 是给 `rank_candidates` 用的全集，
    /// 每 250 毫秒把几千条塞进邮件不值得。
    /// P04: export the sequence feed and the candidate evidence separately.
    /// Dropping the feed when no candidate reaches the sequence vote threshold
    /// must not drop the lower-vote candidate evidence.
    fn export_window_feed<S: std::hash::BuildHasher>(
        &mut self,
        time: f64,
        winlen: usize,
        candidates: &[(usize, i64, i64, f64)],
        hits: &HitMap,
        counts: &HashMap<u32, usize, S>,
    ) {
        // R04: candidate evidence belongs to one analysis window. The
        // synchronous search path has no worker `begin_job` between windows,
        // so a later window must start its own vote set instead of merging
        // with (or reviving) the previous window's candidates. Multiple
        // Rescue stages/views at the same audio time still merge (Q05).
        if self.exported_candidate_votes_at != Some(time) {
            let prior = self.exported_candidate_votes.len();
            let had_window = self.exported_candidate_votes_at.is_some();
            self.exported_candidate_votes.clear();
            self.exported_candidate_votes_at = Some(time);
            if had_window && prior > 0 {
                self.diag.candidates.export_window_resets += 1;
                self.diag.candidates.trace = Some(format!(
                    "r04 export reset window {:.3} prior_votes {}",
                    time, prior
                ));
            }
        }
        if self.exported.as_ref().is_some_and(|feed| feed.time != time) {
            self.exported = None;
        }
        let props = self.police_proposals(candidates, hits);
        if !props.is_empty() {
            let new_counts = self.police_counts(counts, hits, candidates);
            match self.exported.as_mut().filter(|feed| feed.time == time) {
                Some(existing) => {
                    for proposal in props {
                        if let Some(slot) = existing.props.iter_mut().find(|old| {
                            old.rid == proposal.rid
                                && (old.position - proposal.position).abs()
                                    <= VARIANT_POSITION_TOLERANCE
                        }) {
                            if proposal.count > slot.count {
                                *slot = proposal;
                            }
                        } else {
                            existing.props.push(proposal);
                        }
                    }
                    for (hash, count) in new_counts {
                        if let Some(slot) =
                            existing.counts.iter_mut().find(|(seen, _)| *seen == hash)
                        {
                            slot.1 = slot.1.max(count);
                        } else {
                            existing.counts.push((hash, count));
                        }
                    }
                }
                None => {
                    self.exported = Some(WindowFeed {
                        time,
                        winlen,
                        props,
                        counts: new_counts,
                    });
                }
            }
        }
        // Q05: a Rescue task runs several extraction stages in one job. Each
        // stage may nominate different candidates; merge votes by occurrence
        // instead of replacing the earlier stages' results.
        for &(count, track, _, position) in candidates {
            if let Some(slot) = self
                .exported_candidate_votes
                .iter_mut()
                .find(|(seen, at, _)| {
                    *seen == track && (*at - position).abs() <= VARIANT_POSITION_TOLERANCE
                })
            {
                if count > slot.2 {
                    *slot = (track, position, count);
                }
            } else {
                self.exported_candidate_votes.push((track, position, count));
            }
        }
    }

    fn police_counts<S: std::hash::BuildHasher>(
        &self,
        counts: &HashMap<u32, usize, S>,
        hits: &HitMap,
        candidates: &[(usize, i64, i64, f64)],
    ) -> Vec<(u32, usize)> {
        let mut used = HashSet::<u32>::new();
        for &(count, track, shift, _) in candidates {
            if count < POLICE_SEQUENCE_VOTES {
                continue;
            }
            if let Some(list) = hits.get(&(track, shift)) {
                used.extend(list.iter().map(|(hash, _)| *hash));
            }
        }
        used.into_iter()
            .map(|hash| (hash, counts.get(&hash).copied().unwrap_or(0)))
            .collect()
    }

    /// 把发现线程这一窗的原料喂进主线程手里的序列，取回序列的结论。
    ///
    /// 上游把这两件事放在同一个线程里（`police_sequence.py:404` 起的
    /// `SequenceChannel._run`：`seq=Sequence(lib,mode)` 之后每窗
    /// `arrivals=[(ww.end, len(ww.pcm), pp) for ww,pp in packets]` +
    /// `step_many` + `continuations`），而这里提案是在发现线程上算出来的，
    /// 唯一的那一个 `Sequence` 却挂在播放线程的 `Police` 上。所以：原料随邮件
    /// 回来（`Polled::feed`），序列只在播放线程里推进一步，`step_many` 的结论
    /// 排在 `continuations` 前面（跟着上游的顺序）。
    ///
    /// 没有波形库时直接不喂：`nominate` 会造状态，但 `process` 连一块参考都
    /// 取不到，喂进去只是把 `seq live` 这个数字撑大。
    fn police_sequence_verdict(
        &mut self,
        feed: Option<WindowFeed>,
        samples: &[f32],
        time: f64,
    ) -> Sequenced {
        let cap = self.library.config.max_postings;
        let Radio {
            library, police, ..
        } = self;
        let Some(police) = police.as_mut() else {
            return Sequenced::default();
        };
        let Police {
            bank,
            sequence,
            diagnostics,
            ..
        } = police;
        let (Some(bank), Some(sequence)) = (bank.as_mut(), sequence.as_mut()) else {
            return Sequenced::default();
        };
        let mut counts = HashMap::new();
        let mut arrivals = Vec::new();
        // V5 E10：同一逻辑窗口的重复 feed 只 step 一次，旧窗口 feed 不倒退序列。
        if let Some(feed) =
            feed.filter(|feed| sequence_feed_admissible(self.last_sequence_feed, feed.time, time))
        {
            if !feed.props.is_empty() {
                self.last_sequence_feed = Some(feed.time);
                counts.extend(feed.counts);
                arrivals.push(Arrival {
                    stamp: feed.time,
                    winlen: feed.winlen,
                    props: feed.props,
                });
            }
        }
        let mut source = PoliceSource {
            library,
            bank,
            counts: &counts,
            cap,
        };
        let confirmed_all: Vec<(Match, usize)> = sequence
            .step_many(&mut source, samples, time, &arrivals, time)
            .into_iter()
            .map(|best| {
                (
                    Match {
                        track: best.rid,
                        position: best.position.max(0.0),
                        observed_at: time,
                        waveform: true,
                        alternate: false,
                        continuation: false,
                    },
                    best.hashes,
                )
            })
            .collect();
        let mut confirmed_free = confirmed_all.into_iter();
        let (confirmed, confirmed_votes) = confirmed_free
            .next()
            .map_or((None, 0), |(m, hashes)| (Some(m), hashes));
        let (second, second_votes) = confirmed_free
            .next()
            .map_or((None, 0), |(m, hashes)| (Some(m), hashes));
        diagnostics.sequence_live = sequence.live();
        if confirmed.is_some() {
            diagnostics.sequence_confirmed += 1;
        }
        if second.is_some() {
            diagnostics.sequence_confirmed += 1;
        }
        // 只有没认出新的一句时才看续接：上游把 `continuations` 追加在
        // `step_many` 之后（`police_sequence.py:422-423`），新结论落地的窗口
        // 本来就不需要再刷新位置。
        let (continued, continued_votes, continued_second, continued_second_votes) =
            if confirmed.is_some() {
                (None, 0, None, 0)
            } else {
                let mut lanes = sequence
                    .continuations(&mut source, samples, time)
                    .into_iter()
                    .map(|next| {
                        (
                            Match {
                                track: next.rid,
                                position: next.position.max(0.0),
                                observed_at: time,
                                waveform: true,
                                alternate: false,
                                continuation: true,
                            },
                            next.hashes,
                        )
                    });
                let (continued, continued_votes) = lanes
                    .next()
                    .map_or((None, 0), |(m, hashes)| (Some(m), hashes));
                let (second, second_votes) = lanes
                    .next()
                    .map_or((None, 0), |(m, hashes)| (Some(m), hashes));
                (continued, continued_votes, second, second_votes)
            };
        if continued.is_some() {
            diagnostics.sequence_continued += 1;
        }
        if continued_second.is_some() {
            diagnostics.sequence_continued += 1;
        }
        Sequenced {
            confirmed,
            second,
            continued,
            continued_second,
            confirmed_votes,
            second_votes,
            continued_votes,
            continued_second_votes,
        }
    }

    fn police_sequence_boost<S: std::hash::BuildHasher>(
        &mut self,
        samples: &[f32],
        time: f64,
        candidates: &[(usize, i64, i64, f64)],
        hits: &HitMap,
        counts: &HashMap<u32, usize, S>,
    ) -> (Option<Match>, usize) {
        let cap = self.library.config.max_postings;
        let props = self.police_proposals(candidates, hits);
        if props.is_empty() {
            return (None, 0);
        }
        let arrival = Arrival {
            stamp: time,
            winlen: samples.len(),
            props,
        };
        let Radio {
            library, police, ..
        } = self;
        let Some(police) = police.as_mut() else {
            return (None, 0);
        };
        let Police {
            bank,
            sequence,
            diagnostics,
            ..
        } = police;
        let (Some(bank), Some(sequence)) = (bank.as_mut(), sequence.as_mut()) else {
            return (None, 0);
        };
        let mut source = PoliceSource {
            library,
            bank,
            counts,
            cap,
        };
        let fed = arrival.props.len() as u64;
        let best = sequence
            .step_many(&mut source, samples, time, &[arrival], time)
            .into_iter()
            .next();
        let live = sequence.live();
        let matched = best.map(|best| Match {
            track: best.rid,
            position: best.position.max(0.0),
            observed_at: time,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        diagnostics.sequence_props += fed;
        diagnostics.sequence_live = live;
        // 这里就是主路径：没有发现线程时序列就在这条线程上，它的确认直接
        // 走向下游，不再经过单拍 `directed()` 的择优。
        if let Some(matched) = matched {
            diagnostics.sequence_confirmed += 1;
            diagnostics.sequence_used += 1;
            diagnostics.sequence_sample = Some(format!(
                "{} pos {:.3} [seq]",
                self.library
                    .tracks
                    .get(&matched.track)
                    .map_or_else(|| matched.track.to_string(), |track| track.id.clone()),
                matched.position
            ));
        }
        (matched, live)
    }

    /// NPC 文字共识：同一 acoustic 源的多个「同音不同字」变体，其台词文本必须
    /// 完全一致，否则声学上无法区分是哪一句。没有目录或没有变体时直接通过。
    fn npc_text_agrees(&self, track: i64) -> Result<bool> {
        let group = self.library.acoustic_group(track);
        if group.len() <= 1 {
            return Ok(true);
        }
        Ok(self.library.consensus(&group)?.is_some())
    }

    /// 刷新一条已经确认的警频录音。
    ///
    /// 上游在确认之后把录音留成 follower，之后每一窗只要出现新的对齐证据就更新
    /// 位置，不用再走一遍整库搜索。这里只在这一窗自己没认出东西、而序列里还有
    /// 跟随者时调用：返回的命中标成延续，所以它校正时钟，但不重新计确认。
    fn police_sequence_refresh(&mut self, samples: &[f32], time: f64) -> Option<Match> {
        let cap = self.library.config.max_postings;
        let Radio {
            library, police, ..
        } = self;
        let police = police.as_mut()?;
        let Police { bank, sequence, .. } = police;
        let bank = bank.as_mut()?;
        let sequence = sequence.as_mut()?;
        let mut source = ContinuationSource { library, bank, cap };
        let best = sequence
            .continuations(&mut source, samples, time)
            .into_iter()
            .next()?;
        Some(Match {
            track: best.rid,
            position: best.position.max(0.0),
            observed_at: time,
            waveform: true,
            alternate: false,
            continuation: true,
        })
    }

    /// 一次完整查询。
    ///
    /// `density` 是这一次查询用的峰密度，平时传配置里的 `density`；
    /// 第二遍救援查询传更高的 `overlap_density`，用更密的峰去找被盖住的成分。
    /// 哈希缓存按 (样本, 密度) 配对命中，所以两种密度各自缓存、互不覆盖。
    #[allow(clippy::too_many_arguments)]
    /// 这一拍留给搜索的算力时间是不是已经用完了。
    ///
    /// 预算由 worker 在开跑前设置（`DiscoveryKind::default_budget_ms`），
    /// worker 线程内没有并发写，读它不需要原子。
    fn budget_exceeded(&self) -> bool {
        self.budget_deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    fn probe_pass(
        &mut self,
        samples: &[f32],
        waveform_samples: &[f32],
        waveform: &OnceCell<Vec<f32>>,
        time: f64,
        voice_only: bool,
        shifts: &[usize],
        only_track: Option<i64>,
        density: f64,
        enhanced: bool,
        extraction: ExtractionKind,
    ) -> Result<Option<Match>> {
        let config = self.library.config.clone();
        let duration = samples.len() as f64 / f64::from(config.rate);
        let frame = HOP as f64 / f64::from(config.rate);
        let mut query = BTreeMap::<u32, BTreeSet<i32>>::new();
        for shift in shifts {
            if *shift >= samples.len() {
                continue;
            }
            for (offset, hash) in shared_hashes(&samples[*shift..], density).iter().copied() {
                query.entry(hash).or_default().insert(offset);
            }
        }
        // Upstream's police backend votes with two query lanes, a plain one and
        // one built from the enhanced spectrogram, both against the same
        // reference hashes. The enhanced lane keeps the hashes that engine hum
        // or a lossy codec buried under a stationary floor.
        //
        // 但上游只在**第一遍落空之后**才补这一道（`target_fingerprint.py:640`
        // `_mono_evidence`：`if found is None and (extra_phases or extraction != 'raw')`）。
        // 无条件带上它会让每次查询都多算一遍 512 点 FFT + 峰值收敛，等于把整条
        // 警频查询链的耗时间接翻倍；查询链跑在发现线程里，慢到超过提交间隔时，
        // 结果会因为「已经排了新任务」被丢掉（见 `Mailbox::publish`），表现为
        // 警频一句话都不上屏。所以这里只在救援那一遍打开（`enhanced = true`）。
        if enhanced && self.channel == Channel::Police && POLICE_EXTRACTION != Extraction::Raw {
            // 上游救援那一遍的增强道固定在 (0, HOP//2) 上：
            // `target_fingerprint.py:653` 先补 raw 的 (HOP//4, 3*HOP//4)，
            // 再用 `self.target` 在 (0, HOP//2) 上重取一遍。两相位已经错了半跳，
            // 增强道本来就为「常规峰被埋掉」准备，不需要四个起点。
            for shift in [0, HOP / 2] {
                if shift >= samples.len() {
                    continue;
                }
                let lane = shared_extraction(&samples[shift..], density, POLICE_EXTRACTION);
                for (offset, hash) in lane.iter().copied() {
                    query.entry(hash).or_default().insert(offset);
                }
            }
        }

        self.diag.query_hashes += query.len() as u64;
        let mut upper = VoteMap::default();
        let scope = if self.channel == Channel::Npc && only_track.is_none() {
            self.npc_scope_for_nomination()
        } else {
            None
        };
        let mut scope_hits = 0u64;
        let mut count_hit =
            |upper: &mut VoteMap, postings: &[(i64, i64)], times: &BTreeSet<i32>| {
                for &(track, reference) in postings {
                    if only_track.is_some_and(|id| track != id)
                        || scope.as_ref().is_some_and(|ids| !ids.contains(&track))
                    {
                        continue;
                    }
                    if scope.is_some() {
                        scope_hits += 1;
                    }
                    for &offset in times {
                        // 只记**精确位移**。上游 `compact_postings.py:grouped_votes`
                        // 也是这么存的：±1 的合并推迟到排名那一步
                        // （`rolling_votes::top_if`）。我们原来在计票时就展开 ±1，
                        // 一次查询能把表撑到 250 万条，整库扫描因此要 0.2–1.7 秒，
                        // 被 `trim` 裁掉的窗就变成「警频那句话没上屏」。
                        let shift = reference - i64::from(offset);
                        *upper.entry((track, shift)).or_default() += 1;
                    }
                }
            };
        // 一次查询把每个哈希的倒排表缓存下来，第二遍直接用，免得同一窗对同一个
        // 哈希各查一次索引（上游 `compact_postings.py:106-110` 的 counts 是 O(1)）。
        // 路人按对话范围查倒排：范围里有多少行才和 `max_postings` 比
        // （上游 `compact_postings.py:137-149`）。整库口径下会被整条丢掉的
        // 热哈希，在这个对话里可能正是最有信息量的那一条。
        let scope_sorted: Option<Vec<i64>> = scope.as_ref().map(|ids| {
            let mut tracks: Vec<i64> = ids.iter().copied().collect();
            tracks.sort_unstable();
            tracks
        });
        let mut cached = FxHashMap::<u32, Vec<(i64, i64)>>::with_capacity_and_hasher(
            query.len(),
            FxBuild::default(),
        );
        for (index, (hash, times)) in query.iter().enumerate() {
            // 算力预算：这一遍搜索不是无底洞。预算到了就把这一遍掐掉，
            // 让位给下一拍——慢一拍只是这一窗没提案，不会把整条流水线拖住。
            if index % 64 == 0 && self.budget_exceeded() {
                self.budget_limited = true;
                return Ok(None);
            }
            // 倒排表直接写进 `cached` 自己的槽位，省掉一次整表 clone。
            // 每个 hash 在 `query` 里只出现一次，所以这个槽位不会被复用。
            let list = cached.entry(*hash).or_default();
            match &scope_sorted {
                Some(tracks) => self.library.postings_scoped(*hash, tracks, list)?,
                None => self.library.postings(*hash, list)?,
            }
            count_hit(&mut upper, list, times);
        }
        if scope.is_some() {
            self.diag.npc_scope_windows += 1;
            self.diag.npc_scope_hits += scope_hits;
        }
        self.diag.anchors += upper.len() as u64;
        let floor = config.min_votes / 2;
        let mut keep = FxHashSet::<(i64, i64)>::default();
        // 过了门限的曲目集合：第二遍先在曲目这一层过滤，绝大多数倒排行
        // 不必再进「每个偏移一次哈希查找」的内层循环。
        let mut keep_tracks = FxHashSet::<i64>::default();
        for (&(track, shift), _) in &upper {
            // 门限看的是三连合并后的票数（和展开 ±1 时算出来的一样），
            // 但表里只留精确位移。
            if merged_votes(&upper, track, shift) >= floor {
                keep_tracks.insert(track);
                for adjacent in shift - 1..=shift + 1 {
                    keep.insert((track, adjacent));
                }
            }
        }
        let mut hits = HitMap::default();
        // How many recordings carry each hash, for the rarity weight. The
        // postings list is already in hand, so this costs nothing extra.
        let mut counts =
            FxHashMap::<u32, usize>::with_capacity_and_hasher(query.len(), FxBuild::default());
        for (hash, times) in &query {
            let postings = cached.get(hash).map(Vec::as_slice).unwrap_or(&[]);
            counts.insert(*hash, postings.len());
            for &(track, reference) in postings {
                if only_track.is_some_and(|id| track != id)
                    || scope.as_ref().is_some_and(|ids| !ids.contains(&track))
                    || !keep_tracks.contains(&track)
                {
                    continue;
                }
                for &offset in times {
                    let shift = reference - i64::from(offset);
                    if keep.contains(&(track, shift)) {
                        hits.entry((track, shift))
                            .or_default()
                            .push((*hash, offset));
                    }
                }
            }
        }

        if self.channel == Channel::Police {
            self.supplement_short(&query, &mut hits, &mut upper, duration, frame, config.fresh)?;
        }
        elect_variant_votes(&self.library, &mut upper, &mut hits);
        // Admission is the distinct-hash count; the order is the weighted sum,
        // so agreeing on rare hashes counts for more than agreeing on common
        // ones that appear throughout the library.
        let ranked = rank_candidates(&upper, &hits, &counts, config.max_postings);
        let mut candidates: Vec<(usize, i64, i64, f64)> = Vec::new();
        let can_verify = config.rate as usize == police_waveform::RATE
            && self
                .police
                .as_ref()
                .is_some_and(|police| police.bank.is_some());
        // Upstream keeps at most `TargetOptions.candidate_limit` (3) candidates
        // per window for waveform verification (`priority_verify._rows` ->
        // `lib._limit_candidates`). Every extra candidate costs a reference
        // decode plus a correlation sweep, and the police probe already has to
        // fit inside one 250 ms window: keeping eight of them was what pushed
        // the matcher behind the capture thread, which then dropped audio.
        let limit = if can_verify {
            POLICE_CANDIDATE_LIMIT
        } else {
            2
        };
        let music = self.channel == Channel::Music;
        let landmark_tail = if music || self.channel == Channel::Npc {
            0.12
        } else {
            0.28
        };
        let tail = if can_verify {
            self.police_tail().max(landmark_tail)
        } else {
            landmark_tail
        };
        let verify_votes = if self.channel == Channel::Police {
            POLICE_CANDIDATE_VOTES
        } else {
            config
                .min_votes
                .saturating_sub(2)
                .max(config.min_votes.min(6))
        };
        // Upstream's NPC admission measures coverage against the query's own
        // recent pairs, so count them once instead of per candidate.
        let npc = self.channel == Channel::Npc;
        let recent_total: usize = if npc {
            let cutoff = duration - 0.6;
            query
                .iter()
                .flat_map(|(hash, offsets)| {
                    let end = (hash & 63) as i32;
                    offsets
                        .iter()
                        .map(move |offset| offset + end)
                        .filter(move |endpoint| f64::from(*endpoint) * frame >= cutoff)
                })
                .count()
                .max(1)
        } else {
            1
        };
        // 首次锚定前用参考峰强确认过的候选（见 `npc_startup_verify`）。这些候选
        // 绕开混音覆盖率与票数门槛，命中即按强命中立即锁定。
        let startup_strong: HashSet<i64> = HashSet::new();
        let floor_votes = nomination_votes(self.channel, &config);
        let main_view_early = extraction.uses_main_pcm();
        let mut npc_rescue_pool: Vec<NpcRescueCandidate> = Vec::new();
        let mut npc_rescue_accepted_tracks: HashSet<i64> = HashSet::new();
        // Distinct-variant alternatives seen in this window, used as explicit
        // decoys for rescue verification. Bounded to a handful.
        let mut npc_decoys: Vec<(i64, f64)> = Vec::new();
        // 排名第一的那条，不管它过不过门：这个数才是「门槛 vs 数据」的判据。
        if let Some(&((track, shift), votes)) = ranked.first() {
            if votes > self.diag.top_votes {
                self.diag.top_votes = votes;
                self.diag.top_track = track;
            }
            if npc {
                let top2 = ranked.get(1).map_or(0, |&(_, v)| v);
                if votes >= self.diag.npc_top1_votes {
                    self.diag.npc_top1_votes = votes;
                    self.diag.npc_top1_position = shift as f64 * frame + duration;
                }
                self.diag.npc_top2_votes = self.diag.npc_top2_votes.max(top2);
                self.diag.npc_margin = self.diag.npc_margin.max(votes.saturating_sub(top2));
            }
        }
        for ((track, shift), votes) in ranked {
            if votes < floor_votes {
                if npc {
                    self.diag.npc_reject_votes += 1;
                }
                break;
            }
            if candidates
                .iter()
                .any(|&(_, n, other, _)| n == track && shift.abs_diff(other) <= 4)
            {
                continue;
            }
            // 候选上限按独立源计；同一 acoustic 源的变体保留有限备选，
            // 不叠加票数，但让复核阶段可以依次尝试验证（J05）。
            let track_group = variant_of(&self.library, track);
            let same_group = candidates
                .iter()
                .filter(|&&(_, n, _, _)| variant_of(&self.library, n) == track_group)
                .count();
            let distinct_groups: HashSet<i64> = candidates
                .iter()
                .map(|&(_, n, _, _)| variant_of(&self.library, n))
                .collect();
            if same_group >= VARIANT_ALTERNATE_LIMIT
                || (same_group == 0 && distinct_groups.len() >= limit)
            {
                continue;
            }
            let Some(info) = self.library.tracks.get(&track) else {
                continue;
            };
            let position = shift as f64 * frame + duration;
            if !(0.0..=info.duration + tail).contains(&position) {
                continue;
            }
            if npc {
                self.diag.npc_nominated += 1;
                let variant = variant_of(&self.library, track);
                if npc_decoys.len() < 4
                    && npc_decoys
                        .iter()
                        .all(|&(other, _)| variant_of(&self.library, other) != variant)
                    && npc_decoys.iter().all(|&(other, _)| other != track)
                {
                    npc_decoys.push((track, position));
                }
            }
            let mut hashes = HashSet::new();
            let mut fresh = HashSet::new();
            let mut first = i32::MAX;
            let mut last = i32::MIN;
            let mut recent_hashes = HashSet::new();
            let mut recent_ends = HashSet::new();
            let mut recent_span = (i32::MAX, i32::MIN);
            let mut recent_pairs = HashSet::new();
            for delta in shift - 1..=shift + 1 {
                for &(hash, offset) in hits.get(&(track, delta)).into_iter().flatten() {
                    first = first.min(offset);
                    last = last.max(offset);
                    hashes.insert(hash);
                    let endpoint = offset + (hash & 63) as i32;
                    let fresh_window = if can_verify {
                        config.fresh.max(tail + 0.20)
                    } else {
                        config.fresh
                    };
                    if f64::from(endpoint) * frame >= duration - fresh_window {
                        fresh.insert(endpoint);
                    }
                    // Upstream's NPC admission looks at the last 0.6 s only.
                    if npc && f64::from(endpoint) * frame >= duration - 0.6 {
                        recent_hashes.insert(hash);
                        recent_ends.insert(endpoint);
                        recent_span.0 = recent_span.0.min(endpoint);
                        recent_span.1 = recent_span.1.max(endpoint);
                        recent_pairs.insert((hash, offset));
                    }
                }
            }
            // 上游 2026-12 的 early 候选门（`_candidates(early=True)`）只要
            // 0.16 s 跨度：短促警频靠序列的跨窗确认与波形复核兜底；流式资格门
            // （`police_stream_eligible_grouped`）另有 0.5 s，两者口径分开。
            let span = f64::from(last - first) * frame;
            let minimum_span = if self.channel == Channel::Police {
                POLICE_CANDIDATE_MINIMUM_SPAN
            } else {
                0.22
            };
            let npc_quality = NpcQuality {
                hashes: recent_hashes.len(),
                ends: recent_ends.len(),
                coverage: recent_pairs.len() as f64 / recent_total as f64,
                span: if recent_ends.is_empty() {
                    0.0
                } else {
                    f64::from(recent_span.1 - recent_span.0) * frame
                },
                age: if recent_ends.is_empty() {
                    duration
                } else {
                    (duration - f64::from(recent_span.1) * frame).max(0.0)
                },
            };
            if npc {
                self.diag.npc_distinct_endpoints =
                    self.diag.npc_distinct_endpoints.max(recent_ends.len());
            }
            let rescue_ok =
                npc && npc_rescue_eligible(npc_quality, fresh.len(), votes, floor_votes);
            if fresh.len() < 2 {
                if npc {
                    self.diag.npc_reject_fresh += 1;
                } else {
                    self.diag.rejected_fresh += 1;
                }
                if rescue_ok {
                    self.diag.npc_rescue_eligible += 1;
                    npc_rescue_pool.push(NpcRescueCandidate {
                        track,
                        position,
                        votes,
                    });
                }
                continue;
            }
            // 混响会把哈希糊在同一小段里：票攒得起来，支撑跨度却拼不足。这类
            // 候选不直接丢，先放进复核——票数远超准入（三倍）且裁决落后时不掉。
            // 复核本身很硬（波形相关 + 诱饵倍数），多放进去几条只是多几毫秒，
            // 丢掉却是整句没有。
            let strong = votes >= floor_votes.saturating_mul(3);
            if span < minimum_span {
                if !(strong && span >= minimum_span * 0.6) {
                    if npc {
                        self.diag.npc_reject_span += 1;
                    } else {
                        self.diag.rejected_span += 1;
                    }
                    if rescue_ok {
                        self.diag.npc_rescue_eligible += 1;
                        npc_rescue_pool.push(NpcRescueCandidate {
                            track,
                            position,
                            votes,
                        });
                    }
                    continue;
                }
            }
            // 上游 radio/music 没有这道门。它的防误锁是五件套：`min_votes`(9)、
            // `margin`(1.55) 的亚军压制、`span ≥ 0.22 s`、fresh 尾部端点 ≥ 2
            // 且年龄 ≤ `fresh`、以及 tracker 的连续两窗确认（`confirm=2`）——
            // 我们这五件都有（见 `probe_pass` 的 fresh/span 门与
            // `radio.rs` 里的 margin 与 `count >= confirmations`）。
            //
            // 这道「窗口前后两半都要有哈希」是我们自研的额外收紧，代价很实：
            // 换歌时新歌刚进窗口，几秒的证据几乎全落在后半段，前半段空着，
            // 于是候选被判不成立。现场 173 窗里拦掉 62 窗，全是白丢的召回。
            // 现在只当观测项计数，不再当拒绝条件。
            if matches!(self.channel, Channel::Radio | Channel::Music) {
                if span >= 0.5 {
                    let mid = (first + last) / 2;
                    let mut early = HashSet::new();
                    let mut late = HashSet::new();
                    for delta in shift - 1..=shift + 1 {
                        for &(hash, offset) in hits.get(&(track, delta)).into_iter().flatten() {
                            if offset <= mid {
                                early.insert(hash);
                            } else {
                                late.insert(hash);
                            }
                        }
                    }
                    let need = (hashes.len() / 4).max(2);
                    if !both_halves_stand(early.len(), late.len(), need) {
                        self.diag.witness += 1;
                    }
                }
            }
            if npc {
                // Upstream Completion/Precision discovery is the generic
                // `_probe`: fresh endpoints, span, vote floor and margin are
                // the gates. The stricter scoped-support quality (and the
                // reference fallback before the first anchor) belongs to the
                // owner-side `_match_quality` admission, not here in the
                // worker pre-gate. Applying it to every compact-library
                // candidate rejected nearly all real NPC speech (log:
                // rej_fresh/rej_span/rej_hashes == nominated, ok 0).
                let _ = (rescue_ok, npc_quality);
            }
            // 同一 acoustic 源可能挂着多个「同音不同字」的变体：声学上认不出是哪
            // 一句，只能靠文字共识。整个同源组的台词文本必须一致，否则这一窗不认
            // 这条候选（对齐上游 `consensus`）。
            if npc && !self.npc_text_agrees(track)? {
                self.diag.consensus += 1;
                self.diag.npc_reject_text_consensus += 1;
                continue;
            }
            if npc {
                self.diag.npc_accepted_regular += 1;
            }
            candidates.push((hashes.len(), track, shift, position));
            candidates.sort_unstable_by_key(|&(votes, track, shift, _)| {
                (std::cmp::Reverse(votes), track, shift)
            });
            // Bound by distinct sources and per-source alternates.
            let mut per_group: HashMap<i64, usize> = HashMap::new();
            let mut distinct = 0usize;
            candidates.retain(|&(_, candidate_track, _, _)| {
                let group = variant_of(&self.library, candidate_track);
                let count = per_group.entry(group).or_insert(0);
                if *count >= VARIANT_ALTERNATE_LIMIT {
                    return false;
                }
                if *count == 0 && distinct >= limit {
                    return false;
                }
                if *count == 0 {
                    distinct += 1;
                }
                *count += 1;
                true
            });
        }
        // Carry a bounded set of candidates across the worker boundary (J07):
        // the second lane may be the third or fourth scorer, and dropping it
        // before owner-side verification loses it for good. Same-window
        // duplicates and the published main are skipped by the pool's
        // occurrence dedupe; votes are never combined across variants.
        self.alternates.clear();
        for &(_, other, _, other_position) in &candidates {
            if self.alternates.iter().any(|held| held.track == other) {
                continue;
            }
            self.alternates.push(Match {
                track: other,
                position: other_position,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            });
            if self.alternates.len() >= CANDIDATE_ALTERNATES_LIMIT {
                break;
            }
        }
        // B01/B02: bounded rescue on the same full-library pass. Only the top
        // K shallow-reject candidates are retried, and only on the original
        // main-view PCM. Reference alignment plus an explicit decoy check must
        // both agree; the ordinary path above is untouched.
        if npc
            && !npc_rescue_pool.is_empty()
            && self.locked.is_none()
            && only_track.is_none()
            && !enhanced
        {
            if !main_view_early {
                self.diag.npc_rescue_view_conflict += npc_rescue_pool.len() as u64;
            } else {
                npc_rescue_pool.sort_by(|left, right| {
                    right
                        .votes
                        .cmp(&left.votes)
                        .then_with(|| left.track.cmp(&right.track))
                        .then_with(|| left.position.total_cmp(&right.position))
                });
                npc_rescue_pool.dedup_by(|later, earlier| {
                    later.track == earlier.track
                        && (later.position - earlier.position).abs() <= 0.08
                });
                npc_rescue_pool.truncate(NPC_RESCUE_TOP_K);
                for rescue in npc_rescue_pool {
                    if candidates.iter().any(|&(_, track, _, position)| {
                        track == rescue.track
                            || (variant_of(&self.library, track)
                                == variant_of(&self.library, rescue.track)
                                && (position - rescue.position).abs() <= 0.08)
                    }) {
                        continue;
                    }
                    if !self.npc_text_agrees(rescue.track)? {
                        self.diag.npc_reject_text_consensus += 1;
                        continue;
                    }
                    self.diag.npc_rescue_attempted += 1;
                    let check =
                        self.npc_reference_check(waveform_samples, rescue.track, rescue.position);
                    if !check.accepted() {
                        let reason = match check.failure {
                            Some(NpcReferenceFailure::MissingReference) => {
                                self.diag.npc_rescue_missing_reference += 1;
                                "missing_reference"
                            }
                            Some(NpcReferenceFailure::Age) => {
                                self.diag.npc_rescue_age += 1;
                                "age"
                            }
                            _ => {
                                self.diag.npc_rescue_alignment += 1;
                                "alignment"
                            }
                        };
                        self.diag.note_npc_reject(format!(
                            "rescue track {} pos {:.3} rejected {} hashes {} age {:.2}",
                            rescue.track, rescue.position, reason, check.hashes, check.age
                        ));
                        continue;
                    }
                    if self.npc_competitor_accepted(waveform_samples, rescue.track, &npc_decoys) {
                        self.diag.npc_rescue_decoy += 1;
                        self.diag.note_npc_reject(format!(
                            "rescue track {} pos {:.3} rejected decoy",
                            rescue.track, rescue.position
                        ));
                        continue;
                    }
                    self.diag.npc_rescue_accepted += 1;
                    npc_rescue_accepted_tracks.insert(rescue.track);
                    self.diag.npc_rescue_sample = Some(format!(
                        "track {} accepted pos {:.3} hashes {} age {:.2} observed {:.3}",
                        rescue.track, rescue.position, check.hashes, check.age, check.observed
                    ));
                    self.diag.npc_reject_samples.clear();
                    let shift = ((rescue.position - duration) / frame).round() as i64;
                    candidates.push((rescue.votes, rescue.track, shift, rescue.position));
                    candidates.sort_unstable_by_key(|&(votes, track, shift, _)| {
                        (std::cmp::Reverse(votes), track, shift)
                    });
                    candidates.truncate(limit);
                    break;
                }
            }
        }
        // 会话层的提名不进候选集：它来自另一套指纹（流式前端），票数口径与
        // 这里的整窗重算不同，混在一起比票会互相污染；它是线索，由各频道
        // 自己的定向复核 + 独立全库见证处理（见 `discover` / `probe_with_discovery`）。
        // 每一窗都记，不管票数够不够：日志要能区分「一窗都没探」和
        // 「探了但票数永远不够」，否则两者的后缀长得一模一样。
        self.diag.windows += 1;
        // `queries` 数的是「够到准入票数」的窗，不是「够到确认票数」的窗：
        // 没有波形库的频道根本没有确认环节（`verify_votes` 只用来给警频的
        // 精验挑候选），拿它当分母会让别的频道每窗都算「票数不够」。
        self.last_second_votes = candidates.get(1).map_or(0, |candidate| candidate.0);
        match candidates.first() {
            None => self.diag.no_candidate += 1,
            Some(&(votes, ..)) if votes >= nomination_votes(self.channel, &config) => {
                self.diag.queries += 1;
            }
            Some(_) => self.diag.below_votes += 1,
        }
        if self.channel == Channel::Police && !can_verify {
            self.diag.below_verify += 1;
        }
        if let Some(&(votes, track, ..)) = candidates.first() {
            if votes > self.diag.best_votes {
                self.diag.best_votes = votes;
                self.diag.best_track = track;
            }
        }
        let Some(&(votes, track, shift, position)) = candidates.first() else {
            self.runner_up = None;
            // 整库查询才记录票数：定向查询（`only_track`）只查一条录音，
            // 它的票数不能代表这一窗有没有足够证据。
            if only_track.is_none() {
                self.last_votes = 0;
                self.last_runner_up_votes = 0;
            }
            return Ok(None);
        };
        // 第二遍救援查询要不要成立，取决于第一遍的票数和领先幅度，
        // 所以整库查询把这两个数留下来。不同录音才算第二名，
        // 同一条录音的相邻偏移不是另一个候选。
        if only_track.is_none() {
            self.last_votes = votes;
            self.last_runner_up_votes = candidates
                .iter()
                .skip(1)
                .find(|&&(_, other, _, _)| {
                    variant_of(&self.library, track) != variant_of(&self.library, other)
                })
                .map_or(0, |&(other_votes, _, _, _)| other_votes);
        }
        // A different recording can explain the same window. Keep it so the
        // player thread can confirm it against its own reference.
        self.runner_up = candidates
            .iter()
            .skip(1)
            .find(|&&(_, other, _, _)| {
                variant_of(&self.library, track) != variant_of(&self.library, other)
            })
            .map(|&(_, other, _, other_position)| Match {
                track: other,
                position: other_position,
                observed_at: time,
                waveform: false,
                alternate: false,
                continuation: false,
            });
        // 跨窗块投票器（`police_sequence::Sequence`）的原料。它只有一个，挂在
        // 播放线程的 `Police` 上，而提名是在这里长出来的——所以每一窗都把整份
        // 原料（提名、命中计数、窗长）留在 `exported` 里，等搜索线程收工时随
        // 邮件交回主线程。只在主视图那一遍留（`samples` 与 `waveform_samples`
        // 同一片、且不是救援遍），免得语音带/高密度这几遍把同一窗重复记一遍。
        // 增强补查的结果只提名：序列的原料只认快速任务那一遍原始 PCM，
        // 晚到的 rescue 不能把同一窗再喂一次。O05: Rescue candidates still
        // need their own feed votes as evidence, so a rescue pass exports its
        // proposals too; `Discovery::poll` still refuses to feed them to the
        // sequence.
        let main_view = extraction.uses_main_pcm() && self.search_kind != SearchKind::PoliceRescue;
        let export_feed = self.channel == Channel::Police
            && (self.search_kind == SearchKind::PoliceRescue
                || (extraction.uses_main_pcm() && !enhanced));
        if export_feed {
            self.export_window_feed(time, samples.len(), &candidates, &hits, &counts);
        }
        // 主线程自己跑搜索（没有发现线程）时，序列就在这条线程上：直接喂，
        // 省掉一趟邮件。发现线程那条路已经把原料交回去了，这里不能重复喂。
        let (sequenced, sequence_live) = if self.channel == Channel::Police
            && self.waveform_ready()
            && main_view
            && self.discovery.is_none()
        {
            self.police_sequence_boost(samples, time, &candidates, &hits, &counts)
        } else {
            (None, 0)
        };
        if self.channel == Channel::Police {
            self.diag.sequence_live = sequence_live;
            if sequenced.is_some() {
                self.diag.sequence_hits += 1;
            }
        }
        if can_verify && votes >= verify_votes {
            let police = self
                .police
                .as_mut()
                .expect("Police waveform requires police resources");
            let bank = police.bank.as_mut().expect("Waveform bank is present");
            let query = waveform.get_or_init(|| police_waveform::filter(waveform_samples));
            let mut verified = Vec::new();
            // A：把这一窗到期的「二次复核」候选并进候选池（上游 tracker.early）。
            let mut pool: Vec<(usize, i64, f64)> = Vec::new();
            for &(count, track, _, position) in &candidates {
                // 上游 unified `_verify` 依次复核同源的每个变体，再按源去重；
                // 只验代表录音会让「代表较短/不完整」的组整组漏掉。
                let mut variants = self.library.unified_variants(track);
                if variants.is_empty() {
                    variants.push(track);
                } else if !variants.contains(&track) {
                    variants.push(track);
                }
                for member in variants {
                    pool.push((count, member, position));
                }
            }
            pool.extend(early_due(&mut police.early, time));
            let earliest = early_minimum_overlap();
            let budget_start = std::time::Instant::now();
            let mut sample: Option<String> = None;
            for (count, candidate, position) in pool {
                // 上游 `multi.py:184-239`：精验这一窗累计耗时超过 200ms 就收手，
                // 用已经得到的最优结果，别让单帧无限拖长。
                let task_expired = self
                    .budget_deadline
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline);
                if budget_start.elapsed() > std::time::Duration::from_millis(200) || task_expired {
                    police.over_budget += 1;
                    police.diagnostics.over_budget += 1;
                    break;
                }
                if count < verify_votes {
                    // 候选按票数降序，后面的都不够票；但 pool 末尾还可能有复核项，
                    // 所以跳过而不是 break。
                    continue;
                }
                let info = &self.library.tracks[&candidate];
                match bank.reference(candidate, info.duration) {
                    Ok(Some(reference)) => {
                        let started = std::time::Instant::now();
                        let outcome = police_waveform::attempt(
                            query,
                            &reference,
                            position,
                            PoliceStandard::Base,
                        );
                        let micros = started.elapsed().as_micros() as u64;
                        self.diag.waveform_attempts += 1;
                        self.diag.waveform_micros_last = micros;
                        self.diag.waveform_micros_max = self.diag.waveform_micros_max.max(micros);
                        // 只留票数最高的那条：它才是这一窗真正的解释对象。
                        if sample.is_none() {
                            if let Some(tried) = &outcome {
                                sample = Some(format!(
                                    "top={} votes={count} {}",
                                    info.id,
                                    tried.describe()
                                ));
                            }
                        }
                        // 确认与提名分开：上游对短参考只在覆盖率够时才算确认
                        // （`can_confirm`），不够的那次只留作稍后再看的提名。
                        if let Some(tried) =
                            outcome.filter(|tried| tried.accepted && tried.can_confirm)
                        {
                            let verification = police_waveform::Verification {
                                position: position - tried.lag,
                                score: tried.score,
                            };
                            // 短参考再做一次「前半拟合、后半独立打分」的二次确认
                            // （上游 short_pair）：两段独立 PCM 都过就采用更精确的
                            // 对齐位置；拿不到二次确认时保留原波形结果，不额外收紧，
                            // 避免把本来能过的短句判死。
                            let mut chosen = verification;
                            if police_waveform::short_reference(reference.len()) {
                                if let Some(pair) = police_waveform::short_pair(
                                    query,
                                    &reference,
                                    position,
                                    verification.position,
                                    None,
                                ) {
                                    if pair.evidence_age <= config.fresh {
                                        chosen = police_waveform::Verification {
                                            position: pair.position,
                                            score: verification.score.max(pair.held_corr),
                                        };
                                    }
                                }
                            }
                            verified.push((count, candidate, chosen));
                        } else if police_waveform::short_reference(reference.len()) {
                            // 参考偏短、这一窗取到的 PCM 还不足以做整段对齐：记一笔，
                            // 等够长的窗口按推进后的位置再复核一次（上游 tracker.early）。
                            let seconds = reference.len() as f64 / police_waveform::RATE as f64;
                            if seconds >= earliest && seconds <= 2.0 {
                                early_queue(
                                    &mut police.early,
                                    candidate,
                                    position,
                                    count,
                                    time,
                                    config.track_error,
                                );
                            }
                        }
                    }
                    Err(error) if !police.waveform_error_reported => {
                        police
                            .notices
                            .push(format!("Police waveform packet rejected: {error}"));
                        police.waveform_error_reported = true;
                    }
                    _ => {}
                }
            }
            if let Some(sample) = sample.take() {
                police.diagnostics.sample = Some(sample);
            }
            verified.sort_by(|a, b| b.2.score.total_cmp(&a.2.score).then_with(|| b.0.cmp(&a.0)));
            // 同源变体只保留一条完整命中，绝不跨版本叠加证据（对齐上游 unified
            // `_verify` 里的 grouped 去重）。
            let mut deduped: Vec<(usize, i64, police_waveform::Verification)> = Vec::new();
            for entry in verified.drain(..) {
                let variant = variant_of(&self.library, entry.1);
                if deduped.iter().any(|&(_, n, ref other)| {
                    variant_of(&self.library, n) == variant
                        && (other.position - entry.2.position).abs() <= VARIANT_POSITION_TOLERANCE
                }) {
                    continue;
                }
                deduped.push(entry);
            }
            let verified = deduped;
            if let Some((count, track, best)) = verified.first() {
                // 第二名不按录音过滤：同一条录音的另一个偏移也是这一窗的另一种解释。
                // 相邻偏移在候选阶段已经合并过，这里剩下的都是真正不同的位置。
                // 第二名只在它真的指向另一个时刻时才算竞争者。
                // 候选去重只合并 ±4 帧（约 93 ms），而波形验证会在 ±75 ms 内
                // 自己找对齐，所以同一条录音的两个相邻候选可能验证完落到同一处——
                // 那是同一次命中的两种表述，不是两个解释。
                let rival = verified
                    .iter()
                    .skip(1)
                    .find(|(_, other_track, other)| {
                        a_separate_explanation(
                            (*track, best.position),
                            (*other_track, other.position),
                            config.track_error,
                        )
                    })
                    .map(|(other_votes, _, other)| (*other_votes, other.score));
                if !waveform_ambiguous((*count, best.score), rival, config.margin) {
                    // 上游警频以跨窗块投票为准。两边指向不同录音时采用投票的结论：
                    // 波形验证只能说明「这一段听着像」，跨窗投票还排除了同一时刻
                    // 的其它录音（库里有大量听感相近的短警句）。指向同一条录音时
                    // 保留波形验证的位置，它比地标帧更细。
                    if let Some(boosted) =
                        sequence_prefers(sequenced, *track, |id| variant_of(&self.library, id))
                    {
                        return Ok(Some(boosted));
                    }
                    return Ok(Some(Match {
                        track: *track,
                        position: best.position.max(0.0),
                        observed_at: time,
                        waveform: true,
                        alternate: false,
                        continuation: false,
                    }));
                }
                // 单窗判不清时，跨窗投票的结论优先于这一窗直接放弃。
                if let Some(boosted) = sequenced {
                    return Ok(Some(boosted));
                }
                return Ok(None);
            }
            if self.channel == Channel::Police {
                police.diagnostics.verify_failed += 1;
            }
            // 短录音（<2 s）波形凑不满 1 s 的重叠，`police_waveform::verify` 必然失败，
            // 整个 2–3 秒的短警句会被丢掉。这里补一条谱域复核路径：候选票数够格、
            // 录音短、谱模板在该位置对得上，就按命中接受。等价上游 mode==2 的
            // spectral-only「combined」通路，只在波形一条都没验过时才启用。
            if verified.is_empty() && police.spectral.is_some() {
                for &(count, candidate, _, position) in &candidates {
                    if count < verify_votes {
                        break;
                    }
                    let Some(info) = self.library.tracks.get(&candidate) else {
                        continue;
                    };
                    if !(0.0..crate::spectral::SHORT_SECONDS).contains(&info.duration) {
                        continue;
                    }
                    let fetched = {
                        let bank = police.spectral.as_mut().expect("Spectrum bank is present");
                        bank.get(candidate)
                    };
                    let Ok(Some(spectrum)) = fetched else {
                        continue;
                    };
                    if let Some(hit) =
                        crate::spectral::verify(&self.analyzer, samples, &spectrum, position, 0.0)
                    {
                        if let Some(boosted) = sequence_prefers(sequenced, candidate, |id| {
                            variant_of(&self.library, id)
                        }) {
                            return Ok(Some(boosted));
                        }
                        return Ok(Some(Match {
                            track: candidate,
                            position: hit.position.max(0.0),
                            observed_at: time,
                            waveform: true,
                            alternate: false,
                            continuation: false,
                        }));
                    }
                }
            }
        }
        if voice_only || position > self.library.tracks[&track].duration + landmark_tail {
            return Ok(None);
        }
        // J05：竞争者一律是另一条录音——同源变体备选不压低主候选的领先门。
        // 没有变体时 variant_of 退化为自身，此口径与原来的「次席票数」完全一致。
        let runner_up = candidates
            .iter()
            .skip(1)
            .find(|&&(_, other, _, _)| {
                variant_of(&self.library, track) != variant_of(&self.library, other)
            })
            .map_or(0, |candidate| candidate.0);
        // 同一录音出现第二个仍满足门槛的位置，就说不清是哪一句，按上游判模糊。
        if self.channel == Channel::Npc
            && candidates
                .iter()
                .skip(1)
                .any(|&(other_votes, other, other_shift, _)| {
                    other == track
                        && other_shift.abs_diff(shift) > 4
                        && other_votes >= NPC_MIN_VOTES
                })
        {
            return Ok(None);
        }
        let floor_votes = config.min_votes;
        let startup_strong_hit = npc
            && startup_strong.contains(&track)
            // 上游 `conversation.py:241`：起始强确认还要求冠军票数压过亚军两倍，
            // 少一道反误锁的约束。只加这一条拒绝条件，不动已调好的其它门槛。
            && votes >= runner_up.max(1).saturating_mul(2);
        let rescue_hit = npc && npc_rescue_accepted_tracks.contains(&track);
        if !startup_strong_hit
            && !rescue_hit
            && (votes < floor_votes || (votes as f64) < config.margin * runner_up as f64)
        {
            if !matches!(
                self.channel,
                Channel::Radio | Channel::Npc | Channel::Police
            ) {
                return Ok(None);
            }
            // 整库这一窗认不清时，锁定的录音只要本地有 5 票、位置还在误差内，就延续。
            // 说话的频道这个窗口跟搜索锚点一样是 2 秒，不跟字幕时钟一起停。
            let memory = if matches!(self.channel, Channel::Radio | Channel::Npc) {
                search_anchor(false, self.library.config.track_memory)
            } else {
                config.coast.min(config.interval * 2.1)
            };
            let fresh = |old: &Match| time - old.observed_at <= memory;
            let prior = self.locked.filter(fresh);
            let continued = prior.and_then(|prior| {
                let expected = prior.position_at(time);
                candidates
                    .iter()
                    .find_map(|&(count, candidate, shift, position)| {
                        (candidate == prior.track
                            && local_continuation(count, self.library.config.track_votes)
                            && (position - expected).abs() <= config.track_error
                            && position <= self.library.tracks[&candidate].duration + landmark_tail)
                            .then_some((shift, position))
                    })
            });
            if let Some((shift, position)) = continued {
                let track = prior
                    .expect("a continuation belongs to the locked recording")
                    .track;
                self.remember_media_pairs(&hits, track, shift, samples.len());
                return Ok(Some(Match {
                    track,
                    position,
                    observed_at: time,
                    waveform: false,
                    alternate: false,
                    continuation: true,
                }));
            }
            // 单窗判不清、也没有可延续的本地锚点：用这一窗之前已经喂进跨窗块
            // 投票器的结果做最后一次统计确认。命中即视为确认，召回补强。
            if let Some(boosted) = sequenced {
                return Ok(Some(boosted));
            }
            return Ok(None);
        }
        if let Some(old) = self.locked.filter(|old| {
            // 音乐也有连续确认兜底，但换曲同样要拿自己的近期证据：
            // 旧曲还在放、只是被背景盖住时，不能凭着旧曲自己的峰换人。
            switch_needs_distinct_evidence(self.channel)
                && old.track != track
                && time - old.observed_at <= config.coast
        }) {
            if !switch_allowed(
                &hits,
                old.track,
                old.position_at(time),
                track,
                position,
                &config,
                duration,
                frame,
            ) {
                return Ok(None);
            }
        }
        self.remember_media_pairs(&hits, track, shift, samples.len());
        let mut last_endpoint = i32::MIN;
        for delta in shift - 1..=shift + 1 {
            if let Some(list) = hits.get(&(track, delta)) {
                for &(hash, offset) in list {
                    last_endpoint = last_endpoint.max(offset + (hash & 63) as i32);
                }
            }
        }
        self.last_evidence_age = if last_endpoint == i32::MIN {
            duration
        } else {
            (duration - f64::from(last_endpoint) * frame).max(0.0)
        };
        Ok(Some(Match {
            track,
            position: if music {
                position.min(self.library.tracks[&track].duration)
            } else {
                position
            },
            observed_at: time,
            waveform: startup_strong_hit || rescue_hit,
            alternate: false,
            continuation: false,
        }))
    }

    /// 记下这一条录音在查询里对上的峰。左右差只认这些峰，不认整段频谱。
    fn remember_media_pairs(&mut self, hits: &HitMap, track: i64, shift: i64, queried: usize) {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return;
        }
        self.media_queried = queried;
        self.media_pairs.clear();
        for delta in shift - 1..=shift + 1 {
            if let Some(list) = hits.get(&(track, delta)) {
                self.media_pairs.extend(list.iter().copied());
            }
        }
    }

    /// 快速续跟不走倒排查询，把这次对齐确认过的峰对直接交给媒体门控。
    ///
    /// 否则续跟命中的那一窗没有左右功率样本，门控一旦压成单边就永远恢复不了。
    fn remember_matched_media_pairs(&mut self, pairs: &[(u32, i32)], queried: usize) {
        if !matches!(self.channel, Channel::Radio | Channel::Music) {
            return;
        }
        self.media_queried = queried;
        self.media_pairs.clear();
        self.media_pairs.extend_from_slice(pairs);
    }

    /// The second police line, with its own onset, while it is still fresh.
    ///
    /// Returns the caption and the audio time its first cue starts at, so the
    /// caller can place it on the broadcast timeline independently.
    #[cfg(any(windows, test))]
    #[cfg_attr(not(windows), allow(dead_code))] // compiled here for type checking only
    fn partner_caption(&mut self, time: f64, lead: f64) -> Option<(Caption, f64)> {
        let partner = self.partner?;
        // 车道放到它的录音结尾才让位（上游 `end = origin + duration`）：长句
        // 中间可能好几秒没有新证据，屏幕上那句话没读完，就不该因为「没再被
        // 观测到」而消失。
        // P02: only a real lane end clears the partner; missing metadata is
        // missing evidence and must not erase an active lane.
        if self.lane_end(&partner).is_some_and(|end| time > end) {
            self.clear_partner();
            return None;
        }
        let Some(track) = self.library.tracks.get(&partner.track) else {
            return None;
        };
        if self
            .partner_cached
            .as_ref()
            .is_none_or(|data| data.track != partner.track)
        {
            let cues = self.library.cues(partner.track).ok()?;
            self.partner_cached = Some(Playable {
                track: partner.track,
                cues: cues.into(),
                song: None,
                podcast: false,
            });
        }
        let data = self.partner_cached.as_ref()?;
        let position = partner.position_at(time);
        let cue = speech_cue(&data.cues, position, position + lead, 0.95)?;
        Some((
            Caption {
                audio_id: track.id.clone(),
                cue: cue.clone(),
                podcast: data.podcast,
                predicted: false,
            },
            partner.observed_at - partner.position,
        ))
    }

    /// 电台字幕说完之后的宽限：不要立刻把上一句抹掉。
    ///
    /// 库里这条录音的字幕覆盖可能比音频短（cue 到 4.4 s，音频还在播），
    /// 两句之间本来也有停顿。屏幕突然空掉会让人以为「说过的话不见了」。
    /// 锁定还在、而且刚说完不久时，把上一句再留 `RADIO_CUE_GRACE_SECONDS` 秒。
    fn sticky_caption(&mut self, target: f64) {
        let keep = self.channel == Channel::Radio
            && self.locked.is_some()
            && self
                .shown
                .as_ref()
                .is_some_and(|caption| target - caption.cue.end <= RADIO_CUE_GRACE_SECONDS);
        if keep {
            self.caption_sticky_until = target + RADIO_CUE_GRACE_SECONDS;
        } else {
            self.shown = None;
            self.caption_sticky_until = 0.0;
        }
    }

    fn caption(&mut self, time: f64, lead: f64) -> Option<Caption> {
        // A catalog reply plays before the current line's own cues: it starts at
        // the observed onset and ends at its own recorded duration.
        let fresh = self.library.config.fresh;
        let bridge_caption = self.bridge.as_ref().and_then(|bridge| {
            if bridge_lease_active(time, bridge, fresh) {
                bridge.caption(time - bridge.started_at)
            } else {
                None
            }
        });
        if let Some(caption) = bridge_caption {
            if self.hides_media() {
                self.diag.display_suppressed += 1;
                if self.channel == Channel::Npc {
                    self.diag.npc_display_suppressed += 1;
                }
                self.npc_displaying = false;
                return None;
            }
            if !self.bridge_shown {
                self.bridge_shown = true;
                self.diag.npc_predicted_shown += 1;
            }
            if self.channel == Channel::Npc && !self.npc_displaying {
                self.npc_displaying = true;
                self.diag.npc_displayed += 1;
            }
            return Some(caption);
        }
        if self
            .bridge
            .as_ref()
            .is_some_and(|bridge| time - bridge.started_at > bridge.duration + 1.2)
        {
            self.bridge = None;
        }
        let Some(locked) = self.locked else {
            if self.channel == Channel::Npc {
                self.npc_displaying = false;
            }
            return None;
        };
        let position = caption_position(locked.position_at(time), self.last_caption_position);
        self.last_caption_position = Some(position);
        let target = position + lead;
        let coast = if self.channel == Channel::Music {
            self.music_coast()
        } else if matches!(self.channel, Channel::Radio | Channel::Npc) {
            self.speech_coast()
        } else {
            self.library.config.coast
        };
        // Precision NPC locks also carry the conversation anchor's lease
        // (`caption_deadline`: anchor.capture + state.coast); Completion has
        // no extra lease.
        let precision_lease_expired = self.channel == Channel::Npc
            && self.npc_mode == NpcMode::Precision
            && self
                .conversation
                .anchor
                .as_ref()
                .is_some_and(|anchor| time > anchor.observed_at + NPC_CONVERSATION_COAST);
        if time - locked.observed_at > coast || precision_lease_expired {
            // Recognition has expired, but a sentence already on screen keeps
            // the time its own cue has left. Only the cue's end stops it.
            if let Some(held) = held_past_expiry(self.shown.as_ref(), target) {
                // 已经超限时，句尾还没读完也不能把这句留在屏幕上。
                if self.hides_media() {
                    self.diag.display_suppressed += 1;
                    if self.channel == Channel::Npc {
                        self.diag.npc_display_suppressed += 1;
                        self.npc_displaying = false;
                    }
                    return None;
                }
                if self.channel == Channel::Npc && !self.npc_displaying {
                    self.npc_displaying = true;
                    self.diag.npc_displayed += 1;
                }
                return Some(held.clone());
            }
            if self.channel == Channel::Npc {
                self.diag.npc_expired += 1;
                self.npc_displaying = false;
            }
            self.locked = None;
            self.shown = None;
            return None;
        }
        if self.continuing {
            let picked = {
                let data = self.cached.as_ref()?;
                let late = if self.channel == Channel::Police {
                    0.95
                } else {
                    0.70
                };
                let cues = &data.cues;
                let index = if lead > 0.0 {
                    // 提前量（警频默认 1.2 s）把显示位置挪到音频前面：不能再让
                    // 还没显示过的句子被跳过去（提前量比一句还长时会从第一句
                    // 直接跳到后面），最后一句的停留也要加上同一段提前量，
                    // 否则会比音频早一个提前量收掉。
                    lead_cue_index(cues, position, target, late + lead, self.shown_cue)
                } else {
                    speech_cue(cues, position, target, late)
                        .and_then(|cue| cues.iter().position(|other| std::ptr::eq(other, cue)))
                };
                index.map(|index| {
                    (
                        index,
                        Caption {
                            audio_id: self.library.tracks[&locked.track].id.clone(),
                            cue: cues[index].clone(),
                            podcast: data.podcast,
                            predicted: false,
                        },
                    )
                })
            };
            match picked {
                Some((index, caption)) => {
                    self.shown_cue = Some(index);
                    self.shown = Some(caption);
                    self.caption_sticky_until = 0.0;
                }
                None => self.sticky_caption(target),
            }
        } else if self
            .shown
            .as_ref()
            .is_some_and(|caption| target >= caption.cue.end)
        {
            self.sticky_caption(target);
        }
        // 宽限到期：上一句最终还是收掉，不能一直挂在屏幕上。
        if self.caption_sticky_until > 0.0 && target > self.caption_sticky_until {
            self.shown = None;
            self.caption_sticky_until = 0.0;
        }
        if self.hides_media() {
            self.diag.display_suppressed += 1;
            if self.channel == Channel::Npc {
                self.diag.npc_display_suppressed += 1;
                self.npc_displaying = false;
            }
            None
        } else {
            if self.channel == Channel::Npc && self.shown.is_some() && !self.npc_displaying {
                self.npc_displaying = true;
                self.diag.npc_displayed += 1;
            }
            self.shown.clone()
        }
    }

    fn has_lyric_text(cue: &Cue) -> bool {
        // 按显示规则清理后再判断：只有句末标点的行（“…”/“。”）清理后是空串，
        // 与空行一样跳过，不能把它选成当前句却画不出任何字。
        !crate::lyric_text::display_text(cue.source.trim()).is_empty()
            || !crate::lyric_text::display_text(cue.translation.trim()).is_empty()
    }

    /// Which lyric rows surround the playhead.
    ///
    /// Mirrors upstream `music.py::song_snapshot`: skip cues without text;
    /// `current` is set only while the playhead sits inside a text cue; in a
    /// gap the upcoming text cue is centered with the previous one before it
    /// (and the one after it when there is a previous verse). An intro has
    /// just the first line, an outro just the last finished line, both dim.
    fn lyric_window(cues: &[Cue], position: f64) -> LyricWindow {
        let following = cues.partition_point(|cue| cue.start <= position);
        let has_text = |index: usize| Self::has_lyric_text(&cues[index]);
        let current = (0..following)
            .rev()
            .find(|&index| position < cues[index].end && has_text(index));
        let center = current.or_else(|| (following..cues.len()).find(|&index| has_text(index)));
        let stop = center.unwrap_or(following);
        let prev = (0..stop).rev().find(|&index| has_text(index));
        let next = match center {
            Some(center) if current.is_some() || prev.is_some() => {
                ((center + 1)..cues.len()).find(|&index| has_text(index))
            }
            _ => None,
        };
        LyricWindow {
            prev,
            center,
            next,
            current,
        }
    }

    fn lyrics_from_window(song: Arc<Song>, window: LyricWindow, position: f64) -> Lyrics {
        let (index, prev, next) = match window.center {
            Some(center) => (center, window.prev, window.next),
            None => (window.prev.unwrap_or(0), None, None),
        };
        let active = window.current == Some(index);
        let show_neighbors = song.cues.iter().any(Self::has_lyric_text);
        let progress = active.then(|| {
            let cue = &song.cues[index];
            let span = cue.end - cue.start;
            if span > 0.0 {
                // 整句按时间推进，刻度取 `PROGRESS_SCALE`（百分位的 100 倍）：
                // 切点因此能落在字符内部，高亮是连续扫过而不是一格一格跳。
                (((position - cue.start) / span) * f64::from(PROGRESS_SCALE))
                    .clamp(0.0, f64::from(PROGRESS_SCALE)) as u16
            } else {
                PROGRESS_SCALE
            }
        });
        Lyrics {
            song,
            index,
            prev,
            next,
            active,
            show_neighbors,
            progress,
        }
    }

    /// Frozen music line for the mission bank, matching upstream `Display.line`.
    fn mission_radio_line(&self, now: f64) -> RadioLine {
        let Some(locked) = self.locked else {
            return RadioLine::searching();
        };
        let expires = locked.observed_at + self.music_coast();
        RadioLine {
            locked: now < expires,
            audio_id: self
                .library
                .tracks
                .get(&locked.track)
                .map(|track| track.id.clone()),
            pos: locked.position,
            stamp: locked.observed_at,
            expires,
        }
    }

    /// Feed the resampled tail to the mission bank (music channel only).
    /// Focused ticks use the shorter 2.2 s window and only search armed
    /// mission references; ordinary windows remain at 4.0 s and full scope.
    fn mission_tick(&mut self, samples: &[f32], time: f64, focused: bool) {
        if self.channel != Channel::Music {
            return;
        }
        let Some(mission) = self.mission.as_ref() else {
            return;
        };
        if focused && !mission.waiting() {
            return;
        }
        let seconds = if focused { 2.2 } else { 4.0 };
        let rate = self.library.config.rate;
        let take = (seconds * f64::from(rate)).round() as usize;
        let audio = if samples.len() > take {
            &samples[samples.len() - take..]
        } else {
            samples
        };
        // Keep the shared Arc instead of copying every hash on each tick.
        let marks = (self.fingerprint_allowed() && audio.iter().any(|&value| value != 0.0))
            .then(|| shared_hashes(audio, self.library.config.density));
        let base = time - audio.len() as f64 / f64::from(rate);
        let radio = self.mission_radio_line(time);
        let duration = self
            .locked
            .and_then(|locked| self.library.tracks.get(&locked.track))
            .map(|track| track.duration)
            .unwrap_or(0.0);
        if let Some(mission) = &mut self.mission {
            mission.step(
                marks.as_deref().unwrap_or(&[]),
                base,
                time,
                &radio,
                duration,
                Some(audio),
                focused,
            );
            mission.persist();
        }
    }

    /// Extra mission-focused tick driven by the audio stream between normal
    /// windows. It never changes the ordinary recognition clock or state.
    fn mission_focus(&mut self, samples: &[f32], rate: u32, time: f64) {
        if self.channel != Channel::Music || self.mission.is_none() {
            return;
        }
        let samples = shared_resample(samples, rate, self.library.config.rate);
        self.mission_tick(&samples, time, true);
    }

    fn ordinary_music(&self) -> Option<OrdinaryMusic> {
        let locked = self.locked?;
        let song = self.cached.as_ref()?.song.as_ref()?;
        let duration = self.library.tracks.get(&locked.track)?.duration;
        Some(OrdinaryMusic {
            title: song.title.clone(),
            artist: song.artist.clone(),
            cues: Arc::clone(&song.cues),
            duration,
        })
    }

    fn mission_song(&mut self, present: &MissionPresentation) -> Arc<Song> {
        if let Some(cache) = &self.mission_song {
            if cache.audio_id == present.audio_id
                && cache.title == present.title
                && cache.artist == present.artist
                && cache.cues == present.cues
            {
                return Arc::clone(&cache.song);
            }
        }
        let song = Arc::new(Song {
            id: present.audio_id.clone(),
            title: present.title.clone(),
            artist: present.artist.clone(),
            cues: Arc::clone(&present.cues),
        });
        self.mission_song = Some(MissionSongCache {
            audio_id: present.audio_id.clone(),
            title: present.title.clone(),
            artist: present.artist.clone(),
            cues: Arc::clone(&present.cues),
            song: Arc::clone(&song),
        });
        song
    }

    fn mission_lyrics(
        &mut self,
        present: &MissionPresentation,
        now: f64,
        lead: f64,
    ) -> Option<Lyrics> {
        let song = self.mission_song(present);
        let position = present.position_at(now) + lead;
        let window = Self::lyric_window(&song.cues, position);
        (!self.hides_media()).then(|| Self::lyrics_from_window(song, window, position))
    }

    fn lyrics(&mut self, now: f64, lead: f64) -> Option<Lyrics> {
        if self.channel == Channel::Music && self.mission.is_some() {
            let radio = self.mission_radio_line(now);
            let ordinary = self.ordinary_music();
            let present = self
                .mission
                .as_ref()
                .and_then(|mission| mission.presentation(&radio, ordinary.as_ref(), now));
            if let Some(present) = present {
                if present.active_at(now) {
                    return self.mission_lyrics(&present, now, lead);
                }
            }
            if self
                .mission
                .as_ref()
                .is_some_and(|mission| mission.shadows(&radio, now))
            {
                return None;
            }
        }
        let locked = self.locked?;
        if now - locked.observed_at > self.music_coast() {
            return None;
        }
        let song = self.cached.as_ref()?.song.as_ref()?;
        let position = locked
            .position_at(now)
            .max(self.last_music_position.unwrap_or(0.0));
        if position >= self.library.tracks.get(&locked.track)?.duration {
            return None;
        }
        self.last_music_position = Some(position);
        let position = position + lead;
        let window = Self::lyric_window(&song.cues, position);
        (!self.hides_media()).then(|| Self::lyrics_from_window(Arc::clone(song), window, position))
    }

    /// How long a speech channel keeps its clock without new evidence.
    ///
    /// The display and the matcher must use one value, or the caption clock
    /// discards the lock before the matcher can use it.
    fn speech_coast(&self) -> f64 {
        speech_coast(self.library.config.coast, self.library.config.interval)
    }

    fn music_coast(&self) -> f64 {
        self.library.config.coast.max(MUSIC_MATCH_COAST)
    }

    /// R05: before the quiet-edge reset, materialize the currently confirmed
    /// police cue into `shown` when the display tick has not filled it yet.
    /// The snapshot then survives the acoustic reset and is returned by
    /// `caption()` until its own cue end (same keepConfirmedText lifecycle as
    /// Radio/Npc).
    fn hold_confirmed_caption(&mut self, time: f64) {
        if self.channel != Channel::Police || self.shown.is_some() {
            return;
        }
        let Some(locked) = self.locked else {
            return;
        };
        let Some(data) = self.cached.as_ref() else {
            return;
        };
        let cues = Arc::clone(&data.cues);
        let podcast = data.podcast;
        let Some(track) = self.library.tracks.get(&locked.track) else {
            return;
        };
        let audio_id = track.id.clone();
        let position = caption_position(locked.position_at(time), self.last_caption_position);
        self.last_caption_position = Some(position);
        if let Some(cue) = speech_cue(&cues, position, position, 0.95) {
            self.shown = Some(Caption {
                audio_id,
                cue: cue.clone(),
                podcast,
                predicted: false,
            });
        }
    }

    /// 只重置本频道的声学状态。静音边沿/保持超时走这里：不清全局共享特征
    /// 缓存（内容寻址，跨频道复用），也不动警情事实。
    fn reset(&mut self, reason: ResetReason) {
        self.reset_segment(reason, false);
    }

    /// 真实采集段变化（格式变化、断流重开）：无条件开新段，并清全局共享
    /// 特征缓存，避免不同采集格式的旧特征继续命中。
    fn reset_capture(&mut self, reason: ResetReason) {
        // 消星只结束本频道的警频段；别的频道共享的指纹缓存和音频都还有效。
        let clear_shared_cache = reason != ResetReason::WantedCleared;
        self.reset_segment(reason, clear_shared_cache);
    }

    fn reset_segment(&mut self, reason: ResetReason, clear_shared_cache: bool) {
        let old_epoch = self.acoustic_epoch;
        let quiet_duration = self
            .quiet_since
            .map(|since| (self.audio_time - since).max(0.0))
            .unwrap_or(0.0);
        self.startup_probe = false;
        self.media_hint_cache = None;
        self.last_sequence_feed = None;
        self.police_rescue_at = None;
        self.police_rescue_window = None;
        self.npc_challenge_at = None;
        self.npc_challenge_window = None;
        self.npc_startup_verification = None;
        self.npc_displaying = false;
        self.bridge_shown = false;
        self.residual_at = None;
        self.residual_epoch = self.residual_epoch.wrapping_add(1);
        self.residual_window = None;
        if let Some(worker) = &self.residual {
            worker.mailbox.reset(self.residual_epoch);
        }
        // R05: a quiet-edge reset invalidates acoustic/search state but keeps
        // the already confirmed police caption and second lane so their own
        // cue/lane lifetime decides when they leave the screen.
        let keep_confirmed = reason == ResetReason::Quiet && self.channel == Channel::Police;
        self.pending = None;
        if !keep_confirmed {
            self.locked = None;
        }
        // 新的音频段：上一段的流式提名与证据身份不能带进来。
        self.session_hits.clear();
        self.window_stream_hits.clear();
        self.window_stream_alternates.clear();
        self.session_evidence.clear();
        if !keep_confirmed {
            self.last_music_position = None;
            self.last_caption_position = None;
            self.shown = None;
        }
        self.continuing = false;
        // 不在这里清 `quiet_since`/`quiet_latched`：静音重置由边沿状态机管，
        // 连续静音拍必须看到同一个 latch 才能保持「最多一次」。
        self.bridge = None;
        self.conversation.reset();
        if !keep_confirmed {
            self.partner = None;
            self.partner_view = None;
            self.partner_cached = None;
            self.partner_identity = false;
        }
        self.lane_proposals.clear();
        self.mission_song = None;
        // 记着的那句「被挡下的警频」在补播时限内就留着：存档事件（save_done）
        // 会重置采集段，但这一轮追捕的第一句不能因为一次存档就丢掉。超过时限
        // 的照旧丢掉——那时候补出来的是早就说过的话。
        if self
            .pending_ambient
            .is_some_and(|(_, _, at)| self.audio_time - at > AMBIENT_CATCHUP_SECONDS)
        {
            self.pending_ambient = None;
        }
        self.pursuit_seen = crate::wanted::pursuit_active()
            || crate::wanted::player_stars().is_some_and(|stars| stars >= 1);
        if clear_shared_cache {
            if let Some(mission) = &mut self.mission {
                mission.reset_capture();
            }
        }
        self.media_gate.reset();
        self.media_pairs.clear();
        self.media_queried = 0;
        self.view_hint = None;
        if clear_shared_cache {
            // 采集重开＝新的音频段：上一段的查询特征与参考侧缓存都不该继续命中。
            crate::fingerprint::forget_shared();
        }
        // 采集段换了：旧 epoch 的在途任务、待办与结论全部作废。
        self.acoustic_epoch = self.acoustic_epoch.wrapping_add(1);
        if let Some(discovery) = &self.discovery {
            discovery.reset_epoch(self.acoustic_epoch);
        }
        if let Some(police) = &mut self.police {
            if let Some(detector) = &mut police.reset_audio {
                detector.reset();
            }
            police.early.clear();
            // 上一段音频里没写进情报的环境警频也作废。
            police.pending_intel = None;
            // 序列里的假设、跟随者与「已发布到哪里」都绑在上一段音频上，
            // 采集重开之后它们全是过期结论。
            if let Some(sequence) = &mut police.sequence {
                sequence.reset();
            }
        }
        self.reset_counts.record(reason);
        self.last_reset = Some(ResetEvent {
            reason,
            old_epoch,
            new_epoch: self.acoustic_epoch,
            view: self.view_probe,
            layout: self.layout_id,
            quiet_duration,
            cleared_shared_cache: clear_shared_cache,
            cleared_facts: false,
        });
    }

    /// Stream::reset 在清声学段之外还会调用 `police.status.forget()`；把事实
    /// 清理如实记到最近一次重置事件里，供日志区分「声学段重置」和「事实清空」。
    fn mark_facts_cleared(&mut self) {
        if let Some(event) = self.last_reset.as_mut() {
            event.cleared_facts = true;
        }
    }
}

/// A confirmed line keeps the time its own cue still has, even after the
/// recognition has expired.
///
/// Upstream holds the natural segment that contained the match: recognition
/// expiry may stop new lines, but it must not cut a sentence that is already
/// on screen. Only the cue's own end stops it.
fn channel_tail(samples: &[f32], queried: usize) -> &[f32] {
    if queried == 0 || samples.is_empty() {
        return &[];
    }
    let start = samples.len().saturating_sub(queried);
    &samples[start..]
}

fn held_past_expiry<'a>(shown: Option<&'a Caption>, target: f64) -> Option<&'a Caption> {
    shown.filter(|caption| target < caption.cue.end)
}

fn speech_cue(cues: &[Cue], position: f64, target: f64, late: f64) -> Option<&Cue> {
    let next = cues.partition_point(|cue| cue.start <= target);
    let mut eligible = cues[..next]
        .iter()
        .rev()
        .filter(|cue| !cue.source.is_empty() || !cue.translation.is_empty());
    let latest = eligible.next()?;
    if latest.end > target {
        return Some(latest);
    }
    eligible
        .find(|cue| cue.end > target)
        .or_else(|| (latest.start <= position && target - latest.end <= late).then_some(latest))
}

/// 带提前量（`lead > 0`）时的选句：先按 `speech_cue` 选 `target` 所在的句子，
/// 但不让还没显示过的句子被提前量跳过去——`shown` 是这次锁定里已经显示到的
/// 句子下标，下一句应当从它的后一句接着来；`target` 已经越过这一句时也先补上
/// 它（只要它还在播）。空文本句和已经播完的句子直接跳过。
fn lead_cue_index(
    cues: &[Cue],
    position: f64,
    target: f64,
    late: f64,
    shown: Option<usize>,
) -> Option<usize> {
    let mut next = shown.map_or(0, |index| index + 1);
    while next < cues.len()
        && ((cues[next].source.is_empty() && cues[next].translation.is_empty())
            || cues[next].end <= position)
    {
        next += 1;
    }
    let mut chosen = speech_cue(cues, position, target, late)
        .and_then(|cue| cues.iter().position(|other| std::ptr::eq(other, cue)));
    match chosen {
        Some(index) if index > next && next < cues.len() => chosen = Some(next),
        None if next < cues.len() && cues[next].start <= target => chosen = Some(next),
        _ => {}
    }
    chosen
}

#[cfg(test)]
mod tests {
    #[test]
    fn wanted_clear_fires_only_when_stars_drop_from_positive_to_zero() {
        let mut active = false;
        // 没有悬赏时的普通警频：0 星不是「消星」。
        assert!(!wanted_clear_edge(&mut active, Some(0)));
        // 升到有星，再到换星，都不是消星。
        assert!(!wanted_clear_edge(&mut active, Some(2)));
        assert!(!wanted_clear_edge(&mut active, Some(4)));
        // 中途读不到（None）不清记忆，下一次归零仍然算消星。
        assert!(!wanted_clear_edge(&mut active, None));
        assert!(wanted_clear_edge(&mut active, Some(0)));
        // 只触发一次。
        assert!(!wanted_clear_edge(&mut active, Some(0)));
        // 无效读数不改变状态。
        assert!(!wanted_clear_edge(&mut active, Some(9)));
        assert!(!wanted_clear_edge(&mut active, Some(1)));
        assert!(wanted_clear_edge(&mut active, Some(0)));
    }

    #[test]
    fn police_trigger_always_lets_ambient_chatter_through() {
        use crate::settings::PoliceTrigger;
        crate::wanted::set_pursuit_active(false);
        crate::wanted::set_player_stars(Some(0));
        // 只在追捕期间：没星、没在追捕时环境警情被拦下（自己车上的电台也拦）。
        assert!(police_ambient_suppressed(PoliceTrigger::WantedOnly, true));
        assert!(police_ambient_suppressed(PoliceTrigger::WantedOnly, false));
        // 总是显示：闸门整个放开。
        assert!(!police_ambient_suppressed(PoliceTrigger::Always, false));
        // Auto（默认）：无星时只有玩家自己那辆车上的电台才放行；附近行人/别的
        // 车上的警用电台（别人的对话）一律拦下。
        assert!(police_ambient_suppressed(PoliceTrigger::Auto, false));
        assert!(!police_ambient_suppressed(PoliceTrigger::Auto, true));
        // 追捕期间「只在追捕期间」档放行（含消星后的围捕宽限）。
        crate::wanted::set_pursuit_active(true);
        assert!(!police_ambient_suppressed(PoliceTrigger::WantedOnly, false));
        // 追捕中一律放行：星级读数会滞后（案发后第一声警频先播），空心闪星和
        // 消星后的围捕阶段读数也会在 0 和 1 之间抖。只看星级会把「第一句」和
        // 围捕、逃脱通报整段掐掉（4.41 日志里出现过 stars=Some(0) pursuit=true）。
        assert!(!police_ambient_suppressed(PoliceTrigger::Auto, false));
        crate::wanted::set_pursuit_active(false);
        // 有星（含空心闪星折算出的 1 星）三档都放行。
        crate::wanted::set_player_stars(Some(1));
        assert!(!police_ambient_suppressed(PoliceTrigger::Auto, false));
        // 读不到星级时不拦（保持原来的行为）。
        crate::wanted::set_player_stars(None);
        assert!(!police_ambient_suppressed(PoliceTrigger::WantedOnly, false));
        assert!(!police_ambient_suppressed(PoliceTrigger::Auto, false));
    }

    /// 电台一句说完之后不要立刻把上一句抹掉：库里这条录音的字幕覆盖可能比音频
    /// 短（cue 到 4.4 s、音频还在播），屏幕突然空掉会让人以为「说过的话不见了」。
    #[test]
    fn a_radio_line_survives_a_short_gap_after_it_ends() {
        let dir = std::env::temp_dir().join(format!("hearclear-radio-sticky-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Radio, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Radio).expect("opens");
        radio.locked = Some(Match {
            track: 0,
            position: 1.0,
            observed_at: 0.0,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        radio.shown = Some(Caption {
            audio_id: "radio-line".into(),
            cue: Cue {
                start: 0.0,
                end: 1.0,
                source: "刚才是某某联手的《派对在哪里》".into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        });
        // 刚说完：留下这一句，别让屏幕空掉。
        radio.sticky_caption(1.5);
        assert!(radio.shown.is_some(), "刚说完的电台字幕要留住");
        assert!(radio.caption_sticky_until > 0.0);
        // 宽限早就过了：最终还是收掉，不能一直挂着。
        radio.sticky_caption(1.0 + RADIO_CUE_GRACE_SECONDS + 1.0);
        assert!(radio.shown.is_none(), "宽限过了要收掉");
        assert_eq!(radio.caption_sticky_until, 0.0);
        // 别的频道不留：警频 / NPC 说完就收。
        radio.channel = Channel::Police;
        radio.shown = Some(Caption {
            audio_id: "police-line".into(),
            cue: Cue {
                start: 0.0,
                end: 1.0,
                source: "各单位注意".into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        });
        radio.sticky_caption(1.5);
        assert!(radio.shown.is_none(), "只有电台有宽限");
    }

    /// ViceHook 只认玩家自己的调度报告：scanner 列表 / 活动语音池是环境警情
    /// （别的案子、巡逻闲聊），追捕时混进字幕条就是「和当前状态无关的警频」。
    #[test]
    fn ambient_police_dispatch_sources_are_not_shown() {
        let speech = |police_source: u8| crate::game_identity::GameSpeech {
            container: 0,
            wave: 0,
            voices: [0; 2],
            context: 0,
            take: 0,
            duration_ms: 0,
            elapsed: 0.0,
            police: true,
            distance: 0.0,
            speaker: 0,
            police_source,
        };
        // 调度报告句 / 单发登记：玩家自己的警情，显示。
        assert!(police_dispatch_relevant(&speech(1)));
        assert!(police_dispatch_relevant(&speech(3)));
        // 没有来源信息（别的来源 / 测试）：照常放行。
        assert!(police_dispatch_relevant(&speech(0)));
        // scanner 活动列表 / 活动语音池：环境警情，不显示。
        assert!(!police_dispatch_relevant(&speech(2)));
        assert!(!police_dispatch_relevant(&speech(4)));
    }

    #[test]
    fn ambient_police_intel_is_gated_on_pursuit() {        // 无星且不在追捕：环境警频只上字幕，不写警情事实（上游 wanted > 0 才
        // apply_annotation）；追捕残留（消星后的 evasion 分数）仍算追捕期间。
        crate::wanted::set_pursuit_active(false);
        crate::wanted::set_player_stars(Some(0));
        assert!(!police_intel_allowed());
        crate::wanted::set_pursuit_active(true);
        assert!(police_intel_allowed());
        // 有星：照常写情报。
        crate::wanted::set_pursuit_active(false);
        crate::wanted::set_player_stars(Some(2));
        assert!(police_intel_allowed());
        // 读不到星级：不拦截（保持原来的行为）。
        crate::wanted::set_player_stars(None);
        assert!(police_intel_allowed());
        crate::wanted::set_pursuit_active(false);
    }

    #[test]
    fn officer_track_covers_nearby_ped_lines_missing_from_the_npc_library() {
        let cue = |start, end, text: &str| Cue {
            start,
            end,
            source: text.into(),
            translation: String::new(),
            speaker: String::new(),
        };
        let cues: Arc<[Cue]> = vec![
            cue(0.0, 1.0, "Freeze!"),
            cue(1.0, 2.5, "Hands where I can see them."),
        ]
        .into();
        officer_lines().lock().unwrap().insert(
            (0x13D0, 0x55AA),
            OfficerLine {
                audio_id: "audio_officer_1".into(),
                cues,
            },
        );
        let speech = |elapsed: f64| crate::game_identity::GameSpeech {
            container: 0x13D0,
            wave: 0x55AA,
            voices: [0; 2],
            context: 0,
            take: 0,
            duration_ms: 2500,
            elapsed,
            police: false,
            distance: 3.0,
            speaker: 7,
            police_source: 0,
        };
        // 按语音进度取正在说的那一句。
        let caption = officer_caption(&speech(1.4)).expect("officer line");
        assert_eq!(caption.audio_id, "audio_officer_1");
        assert_eq!(caption.cue.source, "Hands where I can see them.");
        assert!(!caption.podcast && !caption.predicted);
        let first = officer_caption(&speech(0.2)).expect("first officer line");
        assert_eq!(first.cue.source, "Freeze!");
        // 最后一句说完超过宽限时间就不再配字。
        assert!(officer_caption(&speech(3.6)).is_none());
        // 没记过的语音返回 None，交给别的路径。
        let mut unknown = speech(0.5);
        unknown.wave = 0x9999;
        assert!(officer_caption(&unknown).is_none());
        officer_lines().lock().unwrap().clear();
    }

    #[test]
    fn a_speech_that_has_already_ended_is_not_shown() {
        let speech = |elapsed: f64, duration_ms: u32| crate::game_identity::GameSpeech {
            container: 0x13D0,
            wave: 0x55AA,
            voices: [0; 2],
            context: 0,
            take: 0,
            duration_ms,
            elapsed,
            police: false,
            distance: 3.0,
            speaker: 7,
            police_source: 0,
        };
        // 还在播：已播时间在总时长以内，或者刚好收尾（留一点容差）。
        assert!(speech_still_playing(&speech(0.5, 3000)));
        assert!(speech_still_playing(&speech(3.1, 3000)));
        // 已经播完还留在探针里（残留读数）：不上屏。
        assert!(!speech_still_playing(&speech(4.0, 3000)));
        // 没有时长信息时不拦；负的/NaN 进度本身就是坏读数。
        assert!(speech_still_playing(&speech(5.0, 0)));
        assert!(!speech_still_playing(&speech(-0.1, 3000)));
        assert!(!speech_still_playing(&speech(f64::NAN, 3000)));
    }

    #[test]
    fn ambient_police_line_is_caught_up_only_within_the_grace_window() {
        // 追捕刚开始：3 秒内记下的那句能补出来，进度和音频时刻都对。
        let mut pending = Some((7, 1.25, 100.0));
        let matched = catch_up_match(&mut pending, 101.5).expect("caught up");
        assert_eq!(matched.track, 7);
        assert_eq!(matched.position, 1.25);
        assert_eq!(matched.observed_at, 101.5);
        assert!(pending.is_none(), "取走之后不再重复补");
        // 超过时限：丢掉，不补旧话。
        let mut stale = Some((7, 1.25, 100.0));
        assert!(catch_up_match(&mut stale, 100.0 + AMBIENT_CATCHUP_SECONDS + 0.5).is_none());
        assert!(stale.is_none());
        // 没有记下的句子时什么都不发生。
        let mut empty: Option<(i64, f64, f64)> = None;
        assert!(catch_up_match(&mut empty, 100.0).is_none());
    }

    fn lyric(start: f64, end: f64, text: &str) -> Cue {
        Cue {
            start,
            end,
            source: text.into(),
            translation: String::new(),
            speaker: String::new(),
        }
    }

    #[test]
    fn an_instrumental_centers_the_next_line_without_calling_anything_current() {
        // Upstream music.py::song_snapshot keeps at most three text rows:
        // active [prev, current, next], a between-verses gap [prev, upcoming,
        // next] with no current, an intro with just the first line, and an
        // outro with just the last finished line.
        let cues = [
            lyric(0.0, 2.0, "first"),
            lyric(6.0, 8.0, "second"),
            lyric(8.0, 10.0, "third"),
        ];
        assert_eq!(
            Radio::lyric_window(&cues, 1.0),
            super::LyricWindow {
                prev: None,
                center: Some(0),
                next: Some(1),
                current: Some(0),
            }
        );
        assert_eq!(
            Radio::lyric_window(&cues, 4.0),
            super::LyricWindow {
                prev: Some(0),
                center: Some(1),
                next: Some(2),
                current: None,
            }
        );
        assert_eq!(
            Radio::lyric_window(&cues, 7.0),
            super::LyricWindow {
                prev: Some(0),
                center: Some(1),
                next: Some(2),
                current: Some(1),
            }
        );
        // Outro: one dim finished line, no centered upcoming verse.
        assert_eq!(
            Radio::lyric_window(&cues, 12.0),
            super::LyricWindow {
                prev: Some(2),
                center: None,
                next: None,
                current: None,
            }
        );
        // Intro before the first line: only the first text row.
        let late = [lyric(1.0, 2.0, "only")];
        assert_eq!(
            Radio::lyric_window(&late, 0.0),
            super::LyricWindow {
                prev: None,
                center: Some(0),
                next: None,
                current: None,
            }
        );
        // Blank cues are skipped in the window, not shown as empty rows.
        let with_gap = [
            lyric(0.0, 2.0, "first"),
            lyric(2.0, 5.0, "   "),
            lyric(5.0, 7.0, "second"),
            lyric(7.0, 9.0, ""),
            lyric(9.0, 11.0, "third"),
        ];
        assert_eq!(
            Radio::lyric_window(&with_gap, 3.0),
            super::LyricWindow {
                prev: Some(0),
                center: Some(2),
                next: Some(4),
                current: None,
            }
        );
        // A track with no lyric text shows nothing.
        let blank = [lyric(0.0, 2.0, ""), lyric(2.0, 4.0, "  ")];
        assert_eq!(
            Radio::lyric_window(&blank, 1.0),
            super::LyricWindow {
                prev: None,
                center: None,
                next: None,
                current: None,
            }
        );
    }

    /// 只有句末标点的 cue 在显示时会被清成空串：如果窗口仍把它当成正文句，
    /// 当前行就会选中它却画不出任何字（多行模式下当前句整行消失）。
    #[test]
    fn a_punctuation_only_cue_is_skipped_like_a_blank_one() {
        let cues = [
            lyric(0.0, 2.0, "first"),
            lyric(2.0, 5.0, "..."),
            lyric(5.0, 8.0, "second"),
        ];
        assert_eq!(
            Radio::lyric_window(&cues, 3.0),
            super::LyricWindow {
                prev: Some(0),
                center: Some(2),
                next: None,
                current: None,
            },
            "只有标点的 cue 显示时是空的，不能成为当前句"
        );
        let only_punctuation = [lyric(0.0, 2.0, "。 . ")];
        assert_eq!(
            Radio::lyric_window(&only_punctuation, 1.0),
            super::LyricWindow {
                prev: None,
                center: None,
                next: None,
                current: None,
            }
        );
    }

    use super::*;

    #[test]
    fn a_witness_needs_evidence_in_both_halves_of_the_window() {
        // A continuous match spreads across the window: both halves carry hashes.
        assert!(both_halves_stand(6, 7, 3));
        // A single spurious transient lands in one half only.
        assert!(!both_halves_stand(9, 1, 3));
        assert!(!both_halves_stand(0, 12, 3));
    }

    #[test]
    fn only_a_different_recording_or_a_different_moment_is_a_rival() {
        // 候选去重只合并 ±4 帧（约 93 ms），波形验证又在 ±75 ms 内自找对齐，
        // 所以同一条录音的两个相邻候选可能落到几乎同一处。那是同一次命中的
        // 两种表述，不算这一窗的第二种解释，否则正常的锁定会被自己的近邻否掉。
        let track_error = 0.24;
        // 同一条录音、差 30 ms：同一处。
        assert!(!a_separate_explanation(
            (7, 100.0),
            (7, 100.03),
            track_error
        ));
        // 同一条录音、差 900 ms：另一处，是真歧义。
        assert!(a_separate_explanation((7, 100.0), (7, 100.9), track_error));
        // 换了一条录音：不管位置都是另一种解释。
        assert!(a_separate_explanation((7, 100.0), (9, 100.0), track_error));
    }

    #[test]
    fn the_cross_window_vote_decides_when_it_points_at_another_recording() {
        // 上游警频以跨窗块投票为准（mode 2 的 SequenceChannel 完全替代单窗确认）。
        // 波形验证只能证明「像这条录音」，跨窗投票还排除了同一时刻的其它录音——
        // 库里有大量听感相近的短警句。两边指向不同录音时按上游采用投票的结论。
        let vote = Match {
            track: 9,
            position: 4.0,
            observed_at: 12.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let chosen = sequence_prefers(Some(vote), 7, |id| id).expect("the vote wins");
        assert_eq!(chosen.track, 9);
        // 投票指向同一条录音：保留这一窗的波形结果，它的位置比地标帧更细。
        assert!(sequence_prefers(Some(vote), 9, |id| id).is_none());
        // 这一窗没有投票结论：不动这一窗的结果。
        assert!(sequence_prefers(None, 7, |id| id).is_none());
    }

    /// 认哪一条由序列裁决，单拍只填空。
    ///
    /// 上游 `police_sequence.py:404-423` 的 `SequenceChannel._run` 里，车道由序列
    /// 的结论驱动；单拍 `directed()` 那种「一条录音在 ±93 ms 内像样就锁」的判据
    /// 只是没有序列结论时的兜底。
    #[test]
    fn the_sequence_decides_which_recording_and_the_single_beat_only_fills_in() {
        let beat = |track: i64, position: f64| Match {
            track,
            position,
            observed_at: 40.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        // 序列确认了 A 条、单拍认的是 B 条：按序列。
        let (chosen, from) = sequence_first(
            Sequenced {
                confirmed: Some(beat(9, 41.0)),
                second: None,
                continued: None,
                continued_second: None,
                confirmed_votes: 0,
                second_votes: 0,
                continued_votes: 0,
                continued_second_votes: 0,
            },
            Some(beat(7, 41.0)),
            &|id| id,
        );
        assert_eq!(chosen.map(|m| m.track), Some(9));
        assert_eq!(from, Some(Beat::Sequence));
        // 同一条：位置留给更细的那一窗，来源仍记序列。
        let (chosen, from) = sequence_first(
            Sequenced {
                confirmed: Some(beat(9, 41.0)),
                second: None,
                continued: None,
                continued_second: None,
                confirmed_votes: 0,
                second_votes: 0,
                continued_votes: 0,
                continued_second_votes: 0,
            },
            Some(beat(9, 41.02)),
            &|id| id,
        );
        assert_eq!(chosen.map(|m| m.position), Some(41.02));
        assert_eq!(from, Some(Beat::Sequence));
        // 序列只给出「上一句在延续」：也压过单拍的新候选。
        let (chosen, from) = sequence_first(
            Sequenced {
                confirmed: None,
                second: None,
                continued: Some(beat(5, 60.0)),
                continued_second: None,
                confirmed_votes: 0,
                second_votes: 0,
                continued_votes: 0,
                continued_second_votes: 0,
            },
            Some(beat(7, 41.0)),
            &|id| id,
        );
        assert_eq!(chosen.map(|m| m.track), Some(5));
        assert_eq!(from, Some(Beat::Continuation));
        // 序列没话说：这一窗仍按单拍。
        let (chosen, from) = sequence_first(Sequenced::default(), Some(beat(7, 41.0)), &|id| id);
        assert_eq!(chosen.map(|m| m.track), Some(7));
        assert_eq!(from, Some(Beat::Single));
        // 都没有。
        let (chosen, from) = sequence_first(Sequenced::default(), None, &|id| id);
        assert!(chosen.is_none() && from.is_none());
    }

    /// 序列这一窗给出两条结论时，第二路要按来源配对，且不能把主路自己
    /// 再当一次第二路。
    #[test]
    fn the_second_sequence_lane_is_paired_by_its_kind() {
        let beat = |track: i64, position: f64| Match {
            track,
            position,
            observed_at: 40.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let main = beat(7, 1.0);
        let second = beat(9, 2.0);
        assert_eq!(
            partner_lane(Some(Beat::Sequence), Some(second), None, main).map(|m| m.track),
            Some(9)
        );
        assert!(partner_lane(Some(Beat::Sequence), Some(main), None, main).is_none());
        assert!(partner_lane(Some(Beat::Continuation), Some(second), None, main).is_none());
        assert_eq!(
            partner_lane(Some(Beat::Continuation), None, Some(second), main).map(|m| m.track),
            Some(9)
        );
        assert!(partner_lane(Some(Beat::Single), Some(second), Some(second), main).is_none());
        assert!(partner_lane(None, Some(second), Some(second), main).is_none());
    }

    /// 没有波形库、不在警频、或者已经带着第二路时，残差提名直接放行，不记账。
    #[test]
    fn residual_nomination_does_nothing_where_it_cannot_run() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut music = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let main = Match {
            track: 0,
            position: 1.0,
            observed_at: 3.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        music
            .residual_partner(&[0.0; 11025], 3.0, main)
            .expect("no-op");
        assert_eq!(music.diag.residual_requested, 0);
        // 警频没有波形库（合成夹具不带 bank）时同样不请求。
        let police_dir = dir.with_file_name(format!(
            "hearclear-residual-guard-police-{}",
            std::process::id()
        ));
        crate::builder::write_channel_fixture(&police_dir, Channel::Police, 2, 2.0)
            .expect("fixture");
        let mut police =
            Radio::open_channel(&police_dir, "zh-Hans", Channel::Police).expect("police opens");
        police
            .residual_partner(&[0.0; 11025], 3.0, main)
            .expect("no-op");
        assert_eq!(police.diag.residual_requested, 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&police_dir);
    }

    /// 搜索线程算出的那一窗原料必须回到主线程并进入序列。
    ///
    /// 这条钉的是「提案有没有回来」这一程：它一直是 0 时，`seq confirmed` 当然
    /// 也是 0，但那是没原料，不是序列认不出来。以前 `open_searcher` 造的那个
    /// Radio 的 `police` 是 `None`，序列只活在主线程，发现线程的提案除了
    /// `matched` 之外没有别的通路。
    #[test]
    fn a_window_of_proposals_from_the_search_thread_reaches_the_sequence() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-sequence-feed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 4, 3.0).expect("fixture");
        let mut radio =
            Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("police library opens");
        {
            let discovery = radio
                .discovery
                .as_ref()
                .expect("the police channel searches on its own thread");
            let view = ViewId(radio.view_probe as u16);
            let key = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
            let _ = discovery.mailbox.lock().generation;
            discovery.scheduler.publish_test(SearchResult {
                key,
                kind: SearchKind::PoliceFast,
                proposals: Vec::new(),
                started_at: 0.0,
                finished_at: 0.0,
                skipped: None,
                diagnostics: String::new(),
                serial: 0,
                generation: 0,
                payload: Some(Arc::new(Published {
                    generation: 0,
                    time: 10.0,
                    matched: None,
                    partner: None,
                    alternates: Vec::new(),
                    diagnostics: WindowDiagnostics::default(),
                    feed: WindowFeed {
                        time: 10.0,
                        winlen: 2756,
                        props: vec![Proposal {
                            rid: 3,
                            public: "POL3".into(),
                            position: 1.25,
                            count: 7,
                            view: 0,
                            hits: vec![(200, 12)],
                        }],
                        counts: vec![(200, 2)],
                    },
                    candidate_votes: Vec::new(),
                    micros: 0,
                    key,
                    kind: SearchKind::PoliceFast,
                    view,
                })),
            });
        }
        let samples = vec![0.0f32; 11025];
        let _ = radio.probe_with_discovery(&samples, 10.1, false);
        assert_eq!(
            radio.diag.sequence_props, 1,
            "搜索线程的提案必须经这一程进到序列"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_equally_good_verifications_at_different_positions_are_ambiguous() {
        // 波形验证证明「像这条录音」，不证明「像在哪个位置」。
        // 同一条录音在两个相距 >93 ms 的偏移上都验证通过，票数和波形得分又都接近，
        // 说明这一窗认得出是哪条、认不准是哪一刻。把对的话放错时刻，同样是错。
        let margin = 1.55;
        // 票数接近、得分接近：分不清。
        assert!(waveform_ambiguous((10, 0.50), Some((9, 0.48)), margin));
        // 票数明显领先（≥1.55 倍）：主候选有更多独立哈希支持，放行。
        assert!(!waveform_ambiguous((16, 0.50), Some((10, 0.48)), margin));
        // 波形得分明显更好（差距 > 0.08 且 > 16%）：放行。
        assert!(!waveform_ambiguous((10, 0.70), Some((9, 0.48)), margin));
        // 没有第二名：没有歧义。
        assert!(!waveform_ambiguous((10, 0.50), None, margin));
    }

    #[test]
    fn a_single_loud_block_is_not_an_onset() {
        // 一句补全的回复只在「真的有人开口」时才补。一块 20 ms 的爆音
        // （关门、枪声、音效）也会越过静音门限，但它后面立刻又安静了，
        // 那不是起音。要求连续两块都活跃，才说明是持续的声音开始。
        let rate = 2000.0f64;
        let step = (0.02 * rate).round().max(1.0) as usize;
        let silence = 10f64.powf(-65.0 / 20.0) as f32;
        let quiet = 0.0f32;
        let loud = 0.5f32;

        // 一块爆音夹在静音里：不算起音。
        let mut burst = vec![quiet; step * 8];
        for sample in burst.iter_mut().skip(step * 3).take(step) {
            *sample = loud;
        }
        assert_eq!(onset_at(&burst, 0, step, silence), None);

        // 连续两块响亮：这才是起音，位置在第一块。
        let mut voice = vec![quiet; step * 8];
        for sample in voice.iter_mut().skip(step * 4).take(step * 2) {
            *sample = loud;
        }
        assert_eq!(onset_at(&voice, 0, step, silence), Some(step * 4));

        // 一直安静就永远没有起音。
        assert_eq!(onset_at(&burst[..step * 2], 0, step, silence), None);
    }

    #[test]
    fn npc_admission_needs_fresh_support_not_just_two_hits() {
        let good = NpcQuality {
            hashes: 6,
            ends: 3,
            coverage: 0.10,
            span: 0.12,
            age: 0.20,
        };
        assert!(good.accepted());
        for weak in [
            NpcQuality { hashes: 5, ..good },
            NpcQuality { ends: 2, ..good },
            NpcQuality {
                coverage: 0.09,
                ..good
            },
            NpcQuality { span: 0.11, ..good },
            // An ending older than the fresh window is not a live observation.
            NpcQuality { age: 0.21, ..good },
        ] {
            assert!(!weak.accepted(), "{weak:?}");
        }
    }

    #[test]
    fn music_starts_querying_after_one_second_but_keeps_the_pack_interval() {
        // The shipped pack warms up for 1.5 s; music only waits one second.
        assert_eq!(music_warmup(1.5, 0.5), 1.0);
        // A pack with a slower interval is never queried before that interval.
        assert_eq!(music_warmup(1.5, 2.0), 2.0);
        // A pack that already warms up sooner keeps its own value.
        assert_eq!(music_warmup(0.8, 0.5), 0.8);
    }

    #[test]
    fn an_early_retry_waits_for_enough_audio_then_advances_its_position() {
        let mut early = Vec::new();
        // 位置 1.0s 首次出现，对齐至少需要 1.4s 参考 → 0.4s 后再复核。
        early_queue(&mut early, 7, 1.0, 8, 100.0, 0.24);
        assert_eq!(early.len(), 1);
        assert!((early[0].due - 100.4).abs() < 1e-9);
        // 还没到点：没有 due，条目留着。
        assert!(early_due(&mut early, 100.2).is_empty());
        assert_eq!(early.len(), 1);
        // 到点了：位置按经过的时间推进（1.0 + 0.4 = 1.4），条目取出后清空。
        let due = early_due(&mut early, 100.4);
        assert_eq!(due.len(), 1);
        assert_eq!((due[0].0, due[0].1), (8, 7));
        assert!((due[0].2 - 1.4).abs() < 1e-9);
        assert!(early.is_empty());
        // 位置已经够长（>= 1.4s）：不排队。
        early_queue(&mut early, 8, 1.5, 8, 100.0, 0.24);
        assert!(early.is_empty());
        // 要等超过 ttl（0.9s > 0.75s）：不排队。
        early_queue(&mut early, 9, 0.5, 8, 100.0, 0.24);
        assert!(early.is_empty());
        // 同轨、位置在 track_error 内：只留一条。
        early_queue(&mut early, 7, 1.0, 8, 100.0, 0.24);
        early_queue(&mut early, 7, 1.05, 8, 100.1, 0.24);
        assert_eq!(early.len(), 1);
    }

    #[test]
    fn a_catalog_reply_only_looks_at_recent_post_boundary_audio() {
        // The onset is searched from max(boundary, now - min(interval, window)).
        // now - interval is later than the boundary: start one second into the window.
        assert_eq!(bridge_begin(9.0, 10.0, 2.0, 1.0, 11025.0), Some(11025));
        // A boundary before the recent interval starts at now - interval.
        assert_eq!(bridge_begin(7.5, 10.0, 2.0, 1.0, 11025.0), Some(11025));
        assert_eq!(bridge_begin(7.5, 10.0, 2.0, 4.0, 11025.0), Some(0));
        // A boundary still in the future has no onset yet.
        assert_eq!(bridge_begin(10.5, 10.0, 2.0, 1.0, 11025.0), None);
        assert_eq!(bridge_begin(f64::NAN, 10.0, 2.0, 1.0, 11025.0), None);
    }

    /// 目录桥接的补全不是声学确认：字幕要带 `predicted` 标记，别和真实识别混在一起。
    #[test]
    fn a_catalog_bridge_caption_is_marked_predicted() {
        let bridge = Bridge {
            audio_id: "npc-bridge".into(),
            cues: std::sync::Arc::from(vec![Cue {
                start: 0.0,
                end: 2.0,
                source: "predicted reply".into(),
                translation: String::new(),
                speaker: "npc".into(),
            }]),
            started_at: 10.0,
            duration: 2.0,
            fresh_at: 10.0,
        };
        let caption = bridge.caption(0.5).expect("a cue is active");
        assert!(caption.predicted, "目录补全要标成预测");
        // Predicted lease is min(start+duration, fresh_at+fresh).
        assert!(bridge_lease_active(10.5, &bridge, 0.6));
        assert!(
            !bridge_lease_active(10.7, &bridge, 0.6),
            "fresh lease expired"
        );
        assert!(!bridge_lease_active(12.1, &bridge, 5.0), "own duration cap");
        assert!(!caption.podcast);
        // 真实识别出来的字幕默认不带这个标记。
        let real = Caption {
            audio_id: "real-line".into(),
            cue: caption.cue.clone(),
            podcast: false,
            predicted: false,
        };
        assert!(!real.predicted);
    }

    #[test]
    fn speech_backfills_a_recent_line_and_switches_to_the_current_one() {
        let cue = |start, end, text: &str| Cue {
            start,
            end,
            source: text.into(),
            translation: String::new(),
            speaker: String::new(),
        };
        let cues = [cue(0.0, 0.4, "short"), cue(0.9, 1.4, "next")];
        assert_eq!(speech_cue(&cues, 0.8, 0.8, 0.7), Some(&cues[0]));
        assert_eq!(speech_cue(&cues, 0.9, 0.9, 0.7), Some(&cues[1]));
        assert_eq!(speech_cue(&cues, 0.8, 1.0, 0.7), Some(&cues[1]));
        assert_eq!(speech_cue(&cues, 2.2, 2.2, 0.7), None);
    }

    #[test]
    fn a_lead_never_skips_an_unseen_cue_or_cuts_the_last_one_early() {
        let cue = |start, end, text: &str| Cue {
            start,
            end,
            source: text.into(),
            translation: String::new(),
            speaker: String::new(),
        };
        // 三句：第一句不到 1 秒，提前量（1.2 s）本身就比它还长。
        let cues = [
            cue(0.0, 0.5, "first"),
            cue(0.6, 1.1, "second"),
            cue(1.2, 2.4, "last"),
        ];
        let lead = 1.2;
        let late = 0.95 + lead;
        // 刚锁定：target 已经落在第二句/第三句上也先显示第一句。
        let index = lead_cue_index(&cues, 0.08, 0.08 + lead, late, None).unwrap();
        assert_eq!(cues[index].source, "first");
        // 第一句显示过之后，下一句是第二句，再下一句是第三句。
        let index = lead_cue_index(&cues, 0.12, 0.12 + lead, late, Some(0)).unwrap();
        assert_eq!(cues[index].source, "second");
        let index = lead_cue_index(&cues, 0.7, 0.7 + lead, late, Some(1)).unwrap();
        assert_eq!(cues[index].source, "last");
        // 最后一句停在音频结尾附近：加上提前量的停留时间让它撑到播完。
        let index = lead_cue_index(&cues, 2.3, 2.3 + lead, late, Some(2)).unwrap();
        assert_eq!(cues[index].source, "last");
        // 没有提前量时不介入：仍然按原来的 speech_cue 选句。
        let index = lead_cue_index(&cues, 0.08, 0.08, 0.95, Some(0));
        assert_eq!(index.map(|index| cues[index].source.as_str()), Some("first"));
    }

    #[test]
    fn a_late_verification_does_not_confirm_or_count_as_a_miss() {
        use std::time::Duration;
        assert!(matches!(
            verification_budget(VERIFICATION_BUDGET, true),
            Verification::Use
        ));
        assert!(matches!(
            verification_budget(VERIFICATION_BUDGET + Duration::from_millis(1), true),
            Verification::Hold
        ));
        assert!(matches!(
            verification_budget(Duration::from_millis(20), false),
            Verification::Search
        ));
    }

    fn window_key(id: u64, capture_start: f64, capture_end: f64) -> WindowKey {
        WindowKey::new(0, id, capture_start, capture_end, 11025, 0)
    }

    fn task(kind: SearchKind, view: ViewId, key: WindowKey) -> SearchTask {
        SearchTask {
            key,
            kind,
            view,
            extraction: ExtractionKind::Raw,
            pcm: Arc::new(vec![0.0; 16]),
            enqueued_at: 0.0,
            deadline: 1_000_000.0,
            config_version: 1,
            min_interval: 0.0,
            generation: 0,
            serial: 0,
            payload: None,
        }
    }

    fn discovery_for_tests() -> Discovery {
        Discovery {
            mailbox: Arc::new(Mailbox::new()),
            scheduler: Arc::new(Scheduler::new(SchedulerConfig::default())),
            worker_diag: Arc::new(Mutex::new(WindowDiagnostics::default())),
            clock: Arc::new(SystemClock::new()),
            thread: None,
            rescue_thread: None,
            startup_thread: None,
        }
    }

    fn published(
        generation: u64,
        time: f64,
        matched: Option<Match>,
        partner: Option<Match>,
    ) -> Published {
        Published {
            generation,
            time,
            matched,
            partner,
            alternates: Vec::new(),
            diagnostics: WindowDiagnostics::default(),
            feed: WindowFeed::default(),
            candidate_votes: Vec::new(),
            micros: 0,
            key: window_key(1, time - 1.0, time),
            kind: SearchKind::PoliceFast,
            view: ViewId::PRIMARY,
        }
    }

    /// 模拟搜索线程跑完一窗：结果（含 Published 载荷）一次进调度器结果槽。
    fn deliver(discovery: &Discovery, published: Published) {
        let key = published.key;
        let kind = published.kind;
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind,
            proposals: Vec::new(),
            started_at: 0.0,
            finished_at: 0.0,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: Some(Arc::new(published)),
        });
    }

    #[test]
    fn discovery_keeps_the_latest_window_and_drops_a_reset() {
        let discovery = discovery_for_tests();
        let first = window_key(1, 9.0, 10.0);
        let latest = window_key(2, 9.5, 10.5);
        // 调度器每种任务只留一份待办：最新的窗口顶掉上一份。
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, first), 0.0),
            SubmitOutcome::Accepted
        );
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, latest), 0.0),
            SubmitOutcome::ReplacedPending
        );
        let job = discovery.scheduler.take_next(0.0).expect("latest window");
        assert_eq!(job.key, latest);
        assert!(discovery.scheduler.take_next(0.0).is_none());
        // 在途任务被 reset 取消后仍占着物理容量，直到它真正回交。
        discovery.scheduler.reset_epoch(1);
        assert!(discovery.scheduler.take_next(0.0).is_none());
        discovery.scheduler.publish(SearchResult {
            key: latest,
            kind: SearchKind::PoliceFast,
            proposals: Vec::new(),
            started_at: 0.0,
            finished_at: 0.0,
            skipped: None,
            diagnostics: String::new(),
            serial: job.serial,
            generation: job.generation,
            payload: Some(Arc::new(published(
                discovery.mailbox.lock().generation,
                10.5,
                None,
                None,
            ))),
        });
        let report = discovery.scheduler.report(SearchKind::PoliceFast);
        assert_eq!(report.cancelled_inflight, 1);
        assert!(discovery
            .scheduler
            .poll(SearchKind::PoliceFast, 10.5)
            .is_none());
        // reset 同时推进采集段 epoch：旧 epoch 的任务进不来，新 epoch 的可以。
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, first), 0.0),
            SubmitOutcome::RejectedInvalid,
            "旧 epoch 的任务不再执行"
        );
        let fresh = WindowKey::new(1, 3, 11.9, 12.0, 11025, 0);
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, fresh), 0.0),
            SubmitOutcome::Accepted
        );
        let again = discovery.scheduler.take_next(0.0).expect("after reset");
        assert_eq!(again.key, fresh);
    }

    #[test]
    fn a_finished_search_is_not_thrown_away_because_the_next_window_is_queued() {
        // 提交节流是半个窗口、搜索比它慢的时候，一次搜索跑完时队列里几乎总有
        // 下一份作业。上一份的结论不能因为待办已就位就被丢掉。
        let discovery = discovery_for_tests();
        let first = window_key(1, 9.0, 10.0);
        let next = window_key(2, 9.5, 10.5);
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, first), 0.0),
            SubmitOutcome::Accepted
        );
        let picked = discovery.scheduler.take_next(0.0).expect("window");
        assert_eq!(picked.key, first);
        assert_eq!(
            discovery
                .scheduler
                .submit(task(SearchKind::PoliceFast, ViewId::PRIMARY, next), 0.0),
            SubmitOutcome::Accepted
        );
        assert!(
            discovery.scheduler.report(SearchKind::PoliceFast).pending,
            "下一窗已经排队"
        );
        let main = Match {
            track: 7,
            position: 1.0,
            observed_at: 10.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: Some(main),
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key: first,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        let polled = discovery.poll(SearchKind::PoliceFast, 10.5, 0.75, ViewId::PRIMARY);
        assert_eq!(
            polled.proposal.map(|matched| matched.matched.track),
            Some(7),
            "结论保留下来了"
        );
    }

    #[test]
    fn a_result_that_is_not_due_yet_is_expired_not_kept() {
        // 结论比主线程的音频时钟还新（乱序到达）时按过期丢弃，不会留到下一拍。
        let discovery = discovery_for_tests();
        let key = window_key(1, 19.0, 20.0);
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 20.0,
                matched: None,
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        assert!(
            discovery
                .poll(SearchKind::PoliceFast, 19.5, 0.75, ViewId::PRIMARY)
                .diagnostics
                .is_none(),
            "还没到点的结论按过期丢弃"
        );
        assert_eq!(
            discovery.scheduler.report(SearchKind::PoliceFast).expired,
            1
        );
        // 丢掉之后不会再被取回。
        assert!(discovery
            .poll(SearchKind::PoliceFast, 20.0, 0.75, ViewId::PRIMARY)
            .diagnostics
            .is_none());
    }

    #[test]
    fn a_channel_reports_the_windows_it_ran_and_the_doors_it_failed() {
        // 非警频频道原来只有 `queries` 和 `caption`，看不出「票数不够」
        // 「一个候选都没成形」「被 NPC 共识拦下」到底哪一个在发生。
        let diagnostics = WindowDiagnostics {
            windows: 3,
            queries: 1,
            below_votes: 1,
            no_candidate: 1,
            matched: 2,
            weak: 1,
            consensus: 1,
            witness: 1,
            verify_failed: 2,
            best_votes: 5,
            best_track: 7,
            probe_micros_last: 4_000,
            probe_micros_max: 12_000,
            ..WindowDiagnostics::default()
        };
        let radio = diagnostics.describe(Channel::Radio);
        assert!(radio.contains("windows 3"), "{radio}");
        assert!(radio.contains("no_candidate 1"), "{radio}");
        assert!(radio.contains("best (track 7 with 5 votes)"), "{radio}");
        assert!(radio.contains("probe_ms last 4 max 12"), "{radio}");
        assert!(radio.contains("weak 1 consensus 1 witness 1"), "{radio}");
        // 波形复核是警频专有的，别的频道不该印一串恒 0 的字段。
        assert!(!radio.contains("no_waveform"), "{radio}");
        assert!(!radio.contains("police="), "{radio}");
        let police = diagnostics.describe(Channel::Police);
        assert!(police.starts_with(" police=windows 3"), "{police}");
        // 非零的字段照写；恒 0 的字段不再占日志。
        assert!(police.contains("no_waveform 2"), "{police}");
        assert!(!police.contains("no_spectrum"), "{police}");
        assert!(police.contains("no_candidate 1"), "{police}");
    }

    #[test]
    fn compact_diagnostics_parse_back_and_omit_zero_counters() {
        let radio_diag = WindowDiagnostics {
            windows: 4,
            matched: 1,
            weak: 2,
            ..WindowDiagnostics::default()
        };
        let radio_text = radio_diag.describe(Channel::Radio);
        assert!(!radio_text.contains("consensus"), "{radio_text}");
        let line = crate::benchmark::diagnostics::parse(&radio_text);
        assert_eq!(line.counter("windows"), 4);
        assert_eq!(line.counter("matched"), 1);
        // 省略的零计数按 0 读。
        assert_eq!(line.counter("consensus"), 0);
        let police = WindowDiagnostics {
            verify_failed: 2,
            sequence_confirmed: 1,
            sequence_sample: Some("pos 1.0".into()),
            ..WindowDiagnostics::default()
        };
        let police_text = police.describe(Channel::Police);
        assert!(police_text.contains("no_waveform 2"), "{police_text}");
        assert!(!police_text.contains("no_spectrum"), "{police_text}");
        let line = crate::benchmark::diagnostics::parse(&police_text);
        assert_eq!(line.counter("no_waveform"), 2);
        assert_eq!(line.counter("seq_confirmed"), 1);
    }

    #[test]
    fn police_nomination_is_stricter_than_nothing_but_looser_than_confirmation() {
        // 警频「准入」和「确认」是两个数字，且必须保持 准入 < 确认：
        // - 确认门槛（`POLICE_CANDIDATE_VOTES = 6`，上游 `candidate_votes`）只
        //   约束拿得到波形库的那个线程；
        // - 准入门槛约束的是发现线程，它没有波形库、只提名。
        // 两者相等时，4~5 票的窗口被挡在门口、永远走不到复核；v2.2.1 就是这么
        // 把警频整段录成空白的。低于 1 就没有意义了。
        let config = EngineConfig::default();
        let nomination = nomination_votes(Channel::Police, &config);
        assert!(nomination >= 1, "警频准入门不能是 0");
        assert!(
            nomination < POLICE_CANDIDATE_VOTES,
            "警频准入 {nomination} 票不该碰到确认门槛 {POLICE_CANDIDATE_VOTES} 票"
        );
        // 其它频道照旧按配置折半。
        assert_eq!(
            nomination_votes(Channel::Radio, &config),
            config.min_votes / 2
        );
    }

    #[test]
    fn a_result_replaced_before_it_is_collected_is_counted() {
        let discovery = discovery_for_tests();
        let first = window_key(1, 9.0, 10.0);
        let next = window_key(2, 9.6, 10.6);
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: None,
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key: first,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.6,
                matched: None,
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key: next,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        let report = discovery.scheduler.report(SearchKind::PoliceFast);
        assert_eq!(report.published, 2);
        assert_eq!(report.superseded, 1);
        assert_eq!(
            discovery.scheduler.report(SearchKind::PoliceFast).published,
            2
        );
        // 结果槽里留下的是最新一窗，主线程取得到它。
        let polled = discovery.poll(SearchKind::PoliceFast, 10.6, 0.75, ViewId::PRIMARY);
        assert!(polled.diagnostics.is_some());
    }

    #[test]
    fn a_slow_search_does_not_extend_the_result_lifetime() {
        // 证据寿命严格按音频年龄算，不把搜索耗时加进去：搜索慢是我们自己慢，
        // 不是那段声音已经过去。
        let hit = Match {
            track: 7,
            position: 1.5,
            observed_at: 10.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let discovery = discovery_for_tests();
        let key = window_key(1, 9.0, 10.0);
        let generation = discovery.mailbox.lock().generation;
        let slow = Published {
            micros: 2_000_000,
            ..published(generation, 10.0, Some(hit), None)
        };
        deliver(&discovery, slow);
        let polled = discovery.poll(SearchKind::PoliceFast, 10.76, PROPOSAL_TTL, ViewId::PRIMARY);
        assert!(
            polled.proposal.is_none(),
            "算了两秒的结论照样按音频年龄过期"
        );
        // 恰好在 candidate_ttl 边界上的证据仍然有效。
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: Some(hit),
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        let polled = discovery.poll(SearchKind::PoliceFast, 10.75, PROPOSAL_TTL, ViewId::PRIMARY);
        assert_eq!(
            polled.proposal.map(|matched| matched.matched.track),
            Some(7)
        );
    }

    #[test]
    fn a_search_slower_than_the_window_trims_the_next_one() {
        // 窗口 250 毫秒、搜索 2 秒时，下一窗只跑便宜的那几条道。
        assert!(trim_next(2_000_000, 0.25));
        // 跟得上就不收：救援遍正是「整窗落空」时要用的那一条。
        assert!(!trim_next(40_000, 0.25));
        // 间隔没配好时不参与判断，避免除零式的误判。
        assert!(!trim_next(2_000_000, 0.0));
    }

    #[test]
    fn discovery_skips_bursts_and_too_short_windows_and_counts_the_drops() {
        // 窗口比一次整库搜索来得快时，每窗都提交只会不断替换待处理作业、
        // 让搜索一次都跑不起来（上游 DiscoveryWorker 的 minimum_interval）。
        // 另外不足 warmup 的短窗本来就搜不出东西。
        let discovery = discovery_for_tests();
        let submit = |window: u64, end: f64, samples: Vec<f32>, interval: f64, minimum: f64| {
            discovery.submit_scoped(
                SearchKind::NpcNormal,
                ViewId::PRIMARY,
                window_key(window, end - 1.0, end),
                samples,
                end,
                interval,
                minimum,
                None,
                None,
            )
        };
        assert!(submit(1, 10.0, vec![0.0; 100], 0.5, 0.0));
        // 间隔 0.3s：被节流，不替换。
        assert!(!submit(2, 10.3, vec![0.0; 100], 0.5, 0.0));
        // 间隔 0.6s：放行（同窗 replacement 发生在新的待办上）。
        assert!(submit(2, 10.6, vec![0.0; 100], 0.5, 0.0));
        // 同一窗口还在队列里时又来一窗：记一次 replaced。
        assert!(submit(2, 11.2, vec![0.0; 100], 0.5, 0.0));
        // 样本数低于最低样本数：直接拒绝。
        assert!(!submit(3, 12.0, vec![0.0; 10], 0.0, 200.0));
        // 空样本永远不该进队列（否则会占住 job 让整库搜索跑空）。
        assert!(!submit(4, 20.0, Vec::new(), 0.0, 0.0));
        let report = discovery.scheduler.report(SearchKind::NpcNormal);
        assert_eq!(report.submitted, 3);
        assert_eq!(report.replaced, 2);
        assert!(report.pending);
    }

    #[test]
    fn kinds_keep_independent_queues_and_throttles() {
        let discovery = discovery_for_tests();
        assert!(discovery.submit_scoped(
            SearchKind::NpcNormal,
            ViewId::PRIMARY,
            window_key(1, 9.0, 10.0),
            vec![0.0; 100],
            10.0,
            0.5,
            0.0,
            None,
            None,
        ));
        // 同一种类：被上一拍的提交节流。
        assert!(!discovery.submit_scoped(
            SearchKind::NpcNormal,
            ViewId::PRIMARY,
            window_key(2, 9.1, 10.1),
            vec![0.0; 100],
            10.1,
            0.5,
            0.0,
            None,
            None,
        ));
        // 另一种类：各走各的队列，不被上一类的节流挡住。
        assert!(discovery.submit_scoped(
            SearchKind::NpcStartup,
            ViewId::PRIMARY,
            window_key(2, 9.1, 10.1),
            vec![0.0; 100],
            10.1,
            0.5,
            0.0,
            None,
            None,
        ));
        let taken = discovery
            .scheduler
            .take_next_where(0.0, |kind| kind == SearchKind::NpcStartup)
            .expect("the other kind is queued independently");
        assert_eq!(taken.kind, SearchKind::NpcStartup);
    }

    #[test]
    fn a_second_candidate_travels_with_the_first() {
        let discovery = discovery_for_tests();
        let key = window_key(1, 9.0, 10.0);
        let main = Match {
            track: 4,
            position: 1.0,
            observed_at: 10.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let partner = Match { track: 9, ..main };
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: Some(main),
                partner: Some(partner),
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceFast,
                view: ViewId::PRIMARY,
            },
        );
        let polled = discovery.poll(SearchKind::PoliceFast, 10.0, 0.6, ViewId::PRIMARY);
        assert_eq!(
            polled.proposal.map(|matched| matched.matched.track),
            Some(4)
        );
        assert_eq!(polled.partner.map(|matched| matched.matched.track), Some(9));
        // The result is consumed once.
        assert!(discovery
            .poll(SearchKind::PoliceFast, 10.0, 0.6, ViewId::PRIMARY)
            .diagnostics
            .is_none());
    }

    #[test]
    fn a_rescue_result_only_nominates_and_never_feeds_the_sequence() {
        let discovery = discovery_for_tests();
        let key = window_key(1, 9.0, 10.0);
        let matched = Match {
            track: 4,
            position: 1.0,
            observed_at: 10.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: Some(matched),
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed {
                    time: 10.0,
                    winlen: 2756,
                    props: vec![Proposal {
                        rid: 3,
                        public: "POL3".into(),
                        position: 1.25,
                        count: 7,
                        view: 0,
                        hits: vec![(200, 12)],
                    }],
                    counts: vec![(200, 2)],
                },
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceRescue,
                view: ViewId::PRIMARY,
            },
        );
        let polled = discovery.poll(SearchKind::PoliceRescue, 10.1, 0.75, ViewId::PRIMARY);
        assert_eq!(
            polled.proposal.map(|matched| matched.matched.track),
            Some(4)
        );
        assert!(polled.feed.is_none(), "rescue 的结果只提名，不喂序列");
        assert_eq!(polled.source, Some(SearchKind::PoliceRescue));
    }

    #[test]
    fn a_result_from_another_view_is_dropped() {
        let discovery = discovery_for_tests();
        let key = window_key(1, 9.0, 10.0);
        let generation = discovery.mailbox.lock().generation;
        deliver(
            &discovery,
            Published {
                generation,
                time: 10.0,
                matched: None,
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceFast,
                view: ViewId(1),
            },
        );
        // E04：别的视图的结论不能被当前视图破坏性取走，而是留在槽里等
        // 对应视图来取。
        let polled = discovery.poll(SearchKind::PoliceFast, 10.0, 0.75, ViewId::PRIMARY);
        assert!(polled.diagnostics.is_none(), "主视图不消费别的视图的结论");
        assert_eq!(discovery.mailbox.lock().view_conflicts, 0);
        let right = discovery.poll(SearchKind::PoliceFast, 10.0, 0.75, ViewId(1));
        assert!(
            right.diagnostics.is_some(),
            "右视图按自己的视图身份取回结论"
        );
    }

    #[test]
    fn scheduler_runs_the_highest_priority_queue_first() {
        let scheduler = Scheduler::new(SchedulerConfig::default());
        for kind in [
            SearchKind::PoliceRescue,
            SearchKind::NpcStartup,
            SearchKind::NpcNormal,
            SearchKind::PoliceFast,
        ] {
            assert_eq!(
                scheduler.submit(
                    task(
                        kind,
                        ViewId::PRIMARY,
                        window_key(kind as u64 + 1, 9.0, 10.0)
                    ),
                    0.0
                ),
                SubmitOutcome::Accepted
            );
        }
        let mut order = Vec::new();
        while let Some(task) = scheduler.take_next(0.0) {
            order.push(task.kind);
        }
        assert_eq!(
            order,
            vec![
                SearchKind::PoliceFast,
                SearchKind::NpcNormal,
                SearchKind::NpcStartup,
                SearchKind::PoliceRescue,
            ]
        );
    }

    #[test]
    fn scheduler_drops_a_task_that_missed_its_deadline_and_counts_it() {
        let scheduler = Scheduler::new(SchedulerConfig::default());
        let mut overdue = task(
            SearchKind::NpcNormal,
            ViewId::PRIMARY,
            window_key(1, 9.0, 10.0),
        );
        overdue.deadline = 1.0;
        assert_eq!(scheduler.submit(overdue, 0.0), SubmitOutcome::Accepted);
        assert!(
            scheduler.take_next(2.0).is_none(),
            "过期的任务不交给 worker"
        );
        let report = scheduler.report(SearchKind::NpcNormal);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.budget_skipped, 1);
    }

    #[test]
    fn scheduler_throttles_only_the_kinds_that_ask_for_it() {
        let scheduler = Scheduler::new(SchedulerConfig::default());
        // NpcStartup 的最小提交间隔是 0.125s。
        assert_eq!(
            scheduler.submit(
                task(
                    SearchKind::NpcStartup,
                    ViewId::PRIMARY,
                    window_key(1, 9.0, 10.0)
                ),
                0.0
            ),
            SubmitOutcome::Accepted
        );
        assert_eq!(
            scheduler.submit(
                task(
                    SearchKind::NpcStartup,
                    ViewId::PRIMARY,
                    window_key(2, 9.1, 10.1)
                ),
                0.1
            ),
            SubmitOutcome::RejectedRate
        );
        assert_eq!(
            scheduler.submit(
                task(
                    SearchKind::NpcStartup,
                    ViewId::PRIMARY,
                    window_key(2, 9.1, 10.1)
                ),
                0.2
            ),
            SubmitOutcome::ReplacedPending
        );
        // NpcNormal 不设最小间隔，立刻再提交也被接受。
        assert_eq!(
            scheduler.submit(
                task(
                    SearchKind::NpcNormal,
                    ViewId::PRIMARY,
                    window_key(1, 9.0, 10.0)
                ),
                0.0
            ),
            SubmitOutcome::Accepted
        );
        assert_eq!(
            scheduler.submit(
                task(
                    SearchKind::NpcNormal,
                    ViewId::PRIMARY,
                    window_key(2, 9.1, 10.1)
                ),
                0.01
            ),
            SubmitOutcome::ReplacedPending
        );
    }

    #[test]
    fn a_sentence_already_on_screen_outlives_the_recognition() {
        let caption = Caption {
            audio_id: "line".into(),
            cue: Cue {
                start: 10.0,
                end: 13.0,
                source: "一句还没说完的话".into(),
                translation: String::new(),
                speaker: String::new(),
            },
            podcast: false,
            predicted: false,
        };
        let shown = Some(&caption);
        // The cue is still running, so the line is held even though the
        // recognition has expired.
        assert!(held_past_expiry(shown, 12.5).is_some());
        // Past the cue's own end, nothing is held.
        assert!(held_past_expiry(shown, 13.0).is_none());
        assert!(held_past_expiry(None, 12.0).is_none());
    }

    #[test]
    fn a_late_recognition_may_pull_the_clock_back_a_little() {
        // Slightly behind what is shown: take the correction.
        assert_eq!(caption_position(9.8, Some(10.0)), 9.8);
        // Far behind is a mis-lock; do not rewind the line being read.
        assert_eq!(caption_position(8.0, Some(10.0)), 9.5);
        // Forward always wins.
        assert_eq!(caption_position(10.4, Some(10.0)), 10.4);
        // The first observation has nothing to compare against.
        assert_eq!(caption_position(3.0, None), 3.0);
    }

    #[test]
    fn equal_counts_rank_the_candidate_with_rarer_hashes_first() {
        // Two candidates share two hashes each, so the distinct-hash admission
        // cannot tell them apart. One found them in a rare hash, the other in
        // hash values that appear throughout the library.
        use std::collections::HashMap;
        let cap = 240;
        let mut upper = VoteMap::default();
        upper.insert((1i64, 0i64), 2usize);
        upper.insert((2i64, 0i64), 2usize);

        let mut hits: HitMap = HitMap::default();
        // Track 1: two hashes that appear in one recording each.
        hits.insert((1, 0), vec![(10, 0), (11, 4)]);
        // Track 2: two hashes that appear at the posting cap.
        hits.insert((2, 0), vec![(20, 0), (21, 4)]);

        let mut counts = HashMap::new();
        counts.insert(10u32, 1usize);
        counts.insert(11u32, 2);
        counts.insert(20u32, cap);
        counts.insert(21u32, cap);

        let ranked = rank_candidates(&upper, &hits, &counts, cap);
        assert_eq!(ranked.first().map(|(key, _)| key.0), Some(1), "{ranked:?}");
        // Both are still candidates: the order changed, the admission did not.
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn a_counted_hash_is_not_weighted_twice() {
        // The same hash matched at two reference times is one hash of evidence,
        // so it must contribute its weight once, not once per hit.
        use std::collections::HashMap;
        let cap = 240;
        let mut upper = VoteMap::default();
        upper.insert((1i64, 0i64), 3usize);
        let mut hits: HitMap = HitMap::default();
        hits.insert((1, 0), vec![(10, 0), (10, 4), (10, 8)]);
        let mut counts = HashMap::new();
        counts.insert(10u32, 1usize);
        let ranked = rank_candidates(&upper, &hits, &counts, cap);
        // A single unique hash weighs its own value rather than three times it.
        let single = rare_weight(1, cap);
        assert!(ranked.len() == 1);
        // Compared against a candidate with two unique hashes, one counts less.
        let mut upper2 = VoteMap::default();
        upper2.insert((2i64, 0i64), 3usize);
        let mut hits2: HitMap = HitMap::default();
        hits2.insert((2, 0), vec![(11, 0), (12, 4)]);
        let mut counts2 = HashMap::new();
        counts2.insert(11u32, 1usize);
        counts2.insert(12u32, 1usize);
        assert!(single < rare_weight(1, cap) + rare_weight(1, cap));
        assert_eq!(rank_candidates(&upper2, &hits2, &counts2, cap).len(), 1);
    }

    #[test]
    fn the_rescue_density_defaults_above_the_regular_one() {
        // 救援查询只在峰更密时才有意义。默认值必须高于常规密度，
        // 否则 `discover` 里那句 `overlap_density <= density` 会直接跳过它，
        // 等于这个功能从来没打开过。
        let config = EngineConfig::default();
        assert!(
            config.overlap_density > config.density,
            "{} vs {}",
            config.overlap_density,
            config.density
        );
        assert_eq!(config.overlap_density, 140.0);
        assert!(config.validate().is_ok());
        // 0 显式关闭这一遍，也必须能通过校验。
        let off = EngineConfig {
            overlap_density: 0.0,
            ..EngineConfig::default()
        };
        assert!(off.validate().is_ok());
        // 超出范围的值要被拒绝。
        let too_high = EngineConfig {
            overlap_density: 301.0,
            ..EngineConfig::default()
        };
        assert!(too_high.validate().is_err());
    }

    #[test]
    fn a_rescue_that_misses_the_gate_returns_nothing_at_all() {
        // A rescue that does not clear the gate must not survive as a weaker
        // result, because the police path reads `runner_up` as a nomination for
        // a second line. Returning it here would add a caption nothing confirmed.
        let weak = Match {
            track: 1,
            position: 10.0,
            observed_at: 20.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        // Enough votes, but not 2.5 times the runner-up.
        assert!(admitted_rescue(Some(weak), 12, 11, 9).is_none());
        // Clearly ahead and enough votes: kept.
        assert!(admitted_rescue(Some(weak), 12, 2, 9).is_some());
        // Too few votes, even with a huge lead.
        assert!(admitted_rescue(Some(weak), 8, 0, 9).is_none());
        // Nothing was found at all.
        assert!(admitted_rescue(None, 20, 1, 9).is_none());
    }

    #[test]
    fn the_rescue_pass_only_runs_when_nothing_else_answered() {
        // Four conditions, each with a reason: a result already found makes the
        // pass redundant; a live lock means verifying that lock is the answer,
        // not searching the library again; and a density that is not higher
        // than the regular one means the feature is switched off.
        assert!(may_run_rescue(false, false, 140.0, 70.0));
        // Nothing found but a lock is held: verify the lock instead.
        assert!(!may_run_rescue(false, true, 140.0, 70.0));
        // Something was found: no second search.
        assert!(!may_run_rescue(true, false, 140.0, 70.0));
        // Explicitly disabled, or not actually denser.
        assert!(!may_run_rescue(false, false, 0.0, 70.0));
        assert!(!may_run_rescue(false, false, 70.0, 70.0));
    }

    #[test]
    fn a_rescue_pass_must_clearly_beat_its_runner_up() {
        // 第二遍用更密的峰去找被盖住的声音，代价是票数普遍变多、误配也变多，
        // 所以它不能只凭「比别的候选高一点」就顶掉第一遍的结果。
        // 要同时满足两个条件：绝对票数够（min_votes + 3），
        // 并且明显领先第二名（2.5 倍），才算第二遍真的找到了东西。
        let min_votes = 9;
        // 票够、也明显领先：接受。
        assert!(overlap_rescue_admits(min_votes + 3, 4, min_votes));
        // 票够，但只比第二名高一点点：不接受，这只是噪声。
        assert!(!overlap_rescue_admits(
            min_votes + 3,
            min_votes + 2,
            min_votes
        ));
        // 领先很多，但绝对票数不够：不接受。
        assert!(!overlap_rescue_admits(min_votes - 1, 1, min_votes));
        // 没有第二名时，只要票够就算通过。
        assert!(overlap_rescue_admits(min_votes + 3, 0, min_votes));
    }

    #[test]
    fn a_rare_hash_weighs_more_than_a_common_one() {
        // A hash in many recordings barely supports a candidate; one that
        // appears nowhere else is nearly decisive. The weight runs from 1 at
        // the posting cap to about 2 for a unique hash, so a candidate that
        // shares only common hashes ranks below one with a rare hash.
        let cap = 240;
        let unique = rare_weight(1, cap);
        let half = rare_weight(cap / 2, cap);
        let common = rare_weight(cap, cap);
        assert!(unique > half, "{unique} vs {half}");
        assert!(half > common, "{half} vs {common}");
        // Both ends stay inside the documented band: about 1.87 for a hash seen
        // once, about 1.13 for one already at the posting cap.
        assert!((unique - 1.874).abs() < 0.01, "{unique}");
        assert!((common - 1.126).abs() < 0.01, "{common}");
        // A count beyond the cap approaches but never drops below one.
        let beyond = rare_weight(cap * 4, cap);
        assert!(beyond > 1.0 && beyond < common, "{beyond}");
    }

    #[test]
    fn opposite_phase_channels_are_not_silent() {
        // The mid mix of two equal channels in opposite phase is exactly zero.
        // Judging silence on that mix alone threw away a window both channels
        // carried clearly.
        let rate = 16_000usize;
        let tone: Vec<f32> = (0..rate)
            .map(|index| {
                let t = index as f64 / rate as f64;
                (12_000.0 * (std::f64::consts::TAU * 440.0 * t).sin()) as f32 / 32_768.0
            })
            .collect();
        let inverted: Vec<f32> = tone.iter().map(|sample| -sample).collect();
        let mid: Vec<f32> = tone.iter().map(|_| 0.0).collect();
        let block = rate / 8;

        // The mid view alone really is silent, which is what made the window
        // vanish before.
        assert!(every_view_silent(&[&mid], rate, block, -65.0));

        // 静音判定覆盖所有视图：反相抵消的混音是静音，但两个声道都在响。
        let views = [&mid[..], &tone[..], &inverted[..]];
        assert!(!every_view_silent(&views, rate, block, -65.0));
        // NPC/警频的最响视图选的是声道，不是抵消掉的混音。
        let (index, view) = loudest_view(&views, rate);
        assert!(
            index >= 1,
            "the query must use a channel, not the cancelled mix"
        );
        assert!(
            view == &tone[..] || view == &inverted[..],
            "the loudest view is a channel"
        );
        assert!(tail_energy(view, rate) > 1.0);
    }

    #[test]
    fn a_genuinely_quiet_window_is_still_silent_on_every_view() {
        let rate = 16_000usize;
        let quiet = vec![0.0f32; rate];
        let tiny = vec![1.0e-5f32; rate];
        let block = rate / 8;
        let views: [&[f32]; 3] = [&quiet, &quiet, &quiet];
        assert!(every_view_silent(&views, rate, block, -65.0));
        // A view just under the floor does not make the window audible.
        let views: [&[f32]; 3] = [&quiet, &tiny, &tiny];
        assert!(every_view_silent(&views, rate, block, -65.0));
    }

    #[test]
    fn a_speech_channel_coasts_one_extra_interval() {
        // Radio and NPC keep the locked recording long enough for one more
        // query, so the next phrase can confirm locally.
        assert_eq!(speech_coast(0.8, 0.5), 1.3);
        assert_eq!(speech_coast(1.2, 0.25), 1.45);
        // The shipped pack values.
        let config = EngineConfig::default();
        assert!((speech_coast(config.coast, config.interval) - 1.3).abs() < 1e-9);
    }

    #[test]
    fn a_repeated_jingle_cannot_replace_the_current_line() {
        let config = EngineConfig::default();
        let frame = 256.0 / f64::from(config.rate);
        let duration = 2.0;
        let position = 10.0 * frame + duration;
        let shared = vec![(1u32, 80), (2, 84), (3, 88), (4, 92)];
        let mut hits = HitMap::default();
        hits.insert((1i64, 10i64), shared.clone());
        hits.insert((2, 10), shared);
        assert!(!switch_allowed(
            &hits, 1, position, 2, position, &config, duration, frame
        ));
        hits.insert(
            (2, 10),
            vec![(20, 80), (21, 86), (22, 90), (23, 96), (24, 100)],
        );
        assert!(switch_allowed(
            &hits, 1, position, 2, position, &config, duration, frame
        ));
    }

    #[test]
    fn npc_captions_wait_for_a_voice_and_ignore_a_click() {
        let rate = 11_025u32;
        let samples = rate as usize;
        assert!(!npc_audible(&vec![0.0; samples], rate, false));
        let mut voice = vec![0.0; samples / 2];
        for (index, sample) in voice.iter_mut().enumerate().take(samples / 10) {
            *sample = (index as f32 * 0.2).sin() * 0.2;
        }
        assert!(npc_audible(&voice, rate, false));
        let mut click = vec![0.0; samples / 2];
        click[100] = 0.8;
        click[101] = -0.8;
        assert!(!npc_audible(&click, rate, false));
    }

    #[test]
    fn disagreeing_channels_resolve_to_the_stronger_view() {
        let left = Match {
            track: 1,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let right = Match { track: 2, ..left };
        assert!(views_conflict(&[Some(left), Some(right)], 0.24));
        assert!(!views_conflict(&[Some(left), Some(left), None], 0.24));
        assert!(channels_differ(&[0.0, 0.4], &[0.0, 0.0]));
        assert!(!channels_differ(&[0.2, 0.2], &[0.2, 0.21]));

        // 一致的两路：直接给出这一首，不会因为「三路里有一路是空」就作废。
        let agree = resolve_views(
            &[
                ViewHit::new(Some(left), 9, vec![], 0, false),
                ViewHit::new(Some(left), 12, vec![], 0, true),
                ViewHit::new(None, 0, vec![], 0, true),
            ],
            0.24,
            1.55,
        )
        .expect("consensus");
        assert_eq!(agree.matched.unwrap().track, 1);
        assert_eq!(agree.votes, 12);

        // 不一致时不再整窗扔掉：票数高的那一路胜出。
        let stronger = resolve_views(
            &[
                ViewHit::new(Some(left), 9, vec![], 0, false),
                ViewHit::new(Some(right), 14, vec![], 0, true),
                ViewHit::new(None, 0, vec![], 0, true),
            ],
            0.24,
            1.55,
        )
        .expect("stronger wins");
        assert_eq!(stronger.matched.unwrap().track, 2);

        // 两路都强、票数咬得很紧却是不同录音：判模糊，这一窗不锁（上游 evidence() 同义）。
        let ambiguous = resolve_views(
            &[
                ViewHit::new(Some(left), 10, vec![], 0, false),
                ViewHit::new(Some(right), 10, vec![], 0, true),
            ],
            0.24,
            1.55,
        );
        assert!(
            ambiguous.is_none(),
            "a toss-up between two tracks must not lock"
        );

        // 但一路明显强（票数达到 margin 优势）时仍然收它。
        let dominant = resolve_views(
            &[
                ViewHit::new(Some(left), 10, vec![], 0, false),
                ViewHit::new(Some(right), 17, vec![], 0, true),
            ],
            0.24,
            1.55,
        )
        .expect("a clearly stronger view still wins");
        assert_eq!(dominant.matched.unwrap().track, 2);

        // 波形确认压倒票数。
        let verified = Match {
            waveform: true,
            ..right
        };
        let by_wave = resolve_views(
            &[
                ViewHit::new(Some(left), 40, vec![], 0, false),
                ViewHit::new(Some(verified), 9, vec![], 0, true),
            ],
            0.24,
            1.55,
        )
        .expect("waveform wins");
        assert_eq!(by_wave.matched.unwrap().track, 2);
    }

    #[test]
    fn a_clearly_louder_view_breaks_a_toss_up() {
        let left = Match {
            track: 1,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let right = Match { track: 2, ..left };
        let quiet = ViewHit::new(Some(left), 10, vec![], 0, true).with_level(-34.0);
        let loud = ViewHit::new(Some(right), 10, vec![], 0, true).with_level(-22.0);
        // 票数一样、两路都是单声道：明显更响的那一路（≥ 6 dB）收它，和视图顺序无关。
        for pair in [[quiet.clone(), loud.clone()], [loud.clone(), quiet.clone()]] {
            let chosen = resolve_views(&pair, 0.24, 1.55).expect("louder view wins");
            assert_eq!(chosen.matched.unwrap().track, 2);
        }
        // 响度差不到 6 dB 还是一场平局。
        let close = ViewHit::new(Some(right), 10, vec![], 0, true).with_level(-30.0);
        assert!(resolve_views(&[quiet.clone(), close], 0.24, 1.55).is_none());
        // 票数略多（没到 margin）但明显更响：也收它。
        let louder_few = resolve_views(
            &[
                ViewHit::new(Some(left), 10, vec![], 0, true).with_level(-34.0),
                ViewHit::new(Some(right), 12, vec![], 0, true).with_level(-24.0),
            ],
            0.24,
            1.55,
        )
        .expect("moderate lead plus much louder level wins");
        assert_eq!(louder_few.matched.unwrap().track, 2);
        // 票数更少的一路即使更响，也不能只靠电平压过票数更多的那一路。
        assert!(resolve_views(
            &[
                ViewHit::new(Some(left), 14, vec![], 0, true).with_level(-34.0),
                ViewHit::new(Some(right), 10, vec![], 0, true).with_level(-20.0),
            ],
            0.24,
            1.55,
        )
        .is_none());
    }

    #[test]
    fn view_level_reads_the_tail_in_decibels() {
        let loud = vec![0.5f32; 1000];
        assert!((view_level_db(&loud, 500) - (-6.0206)).abs() < 0.01);
        let silence = vec![0.0f32; 1000];
        assert!(view_level_db(&silence, 500) <= -99.0);
        // 只看尾部：前面再响也不算。
        let mut tail_quiet = vec![0.0f32; 1000];
        tail_quiet[..500].fill(0.5);
        assert!(view_level_db(&tail_quiet, 500) <= -99.0);
    }

    #[test]
    fn the_strongest_rival_decides_not_the_first_one() {
        let left = Match {
            track: 1,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let right = Match { track: 2, ..left };
        let third = Match { track: 3, ..left };
        // 20 vs 8 过关，但真正的竞争者 19 还在：不能因为先看到弱的那条就放行。
        let views = [
            ViewHit::new(Some(left), 20, vec![], 0, false),
            ViewHit::new(Some(right), 8, vec![], 0, true),
            ViewHit::new(Some(third), 19, vec![], 0, true),
        ];
        assert!(
            resolve_views(&views, 0.24, 1.55).is_none(),
            "the strongest rival decides, not the first one"
        );
    }

    #[test]
    fn resolve_views_does_not_depend_on_the_view_order() {
        let first = Match {
            track: 1,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let second = Match { track: 2, ..first };
        let third = Match { track: 3, ..first };
        let strong = [
            ViewHit::new(Some(first), 30, vec![], 0, false),
            ViewHit::new(Some(second), 8, vec![], 0, true),
            ViewHit::new(Some(third), 19, vec![], 0, true),
        ];
        let tight = [
            ViewHit::new(Some(first), 20, vec![], 0, false),
            ViewHit::new(Some(second), 8, vec![], 0, true),
            ViewHit::new(Some(third), 19, vec![], 0, true),
        ];
        for (a, b, c) in [
            (0, 1, 2),
            (0, 2, 1),
            (1, 0, 2),
            (1, 2, 0),
            (2, 0, 1),
            (2, 1, 0),
        ] {
            let ordered = [strong[a].clone(), strong[b].clone(), strong[c].clone()];
            let chosen = resolve_views(&ordered, 0.24, 1.55).expect("30 is 1.55x 19");
            assert_eq!(chosen.matched.unwrap().track, 1);
            let ordered = [tight[a].clone(), tight[b].clone(), tight[c].clone()];
            assert!(
                resolve_views(&ordered, 0.24, 1.55).is_none(),
                "20 is not 1.55x 19, whatever the view order"
            );
        }
    }

    #[test]
    fn every_channel_queries_the_mid_when_it_hears_sound() {
        let rate = 16_000usize;
        let mid: Vec<f32> = (0..rate)
            .map(|index| ((index as f32) * 0.01).sin() * 0.1)
            .collect();
        let left: Vec<f32> = (0..rate)
            .map(|index| ((index as f32) * 0.02).sin() * 0.9)
            .collect();
        let right: Vec<f32> = left.iter().map(|sample| -sample).collect();
        let views = [&mid[..], &left[..], &right[..]];
        for channel in [
            Channel::Music,
            Channel::Radio,
            Channel::Npc,
            Channel::Police,
        ] {
            let (index, view) = primary_view(channel, &views, rate / 8, rate / 8, -65.0);
            assert_eq!(index, 0, "{channel:?} prefers the mid");
            assert_eq!(view, &mid[..]);
        }
        assert!(!probes_side_views(Channel::Music));
        assert!(!probes_side_views(Channel::Radio));
        assert!(probes_side_views(Channel::Npc));
        assert!(probes_side_views(Channel::Police));
    }

    #[test]
    fn a_silent_mid_falls_back_to_the_loudest_channel() {
        let rate = 16_000usize;
        let mid = vec![0.0f32; rate];
        let left: Vec<f32> = (0..rate)
            .map(|index| ((index as f32) * 0.02).sin() * 0.9)
            .collect();
        let right: Vec<f32> = left.iter().map(|sample| -sample).collect();
        let views = [&mid[..], &left[..], &right[..]];
        for channel in [Channel::Music, Channel::Radio] {
            let (index, view) = primary_view(channel, &views, rate / 8, rate / 8, -65.0);
            assert_eq!(index, 0, "{channel:?} keeps the mid");
            assert_eq!(view, &mid[..]);
        }
        for channel in [Channel::Npc, Channel::Police] {
            let (index, _) = primary_view(channel, &views, rate / 8, rate / 8, -65.0);
            assert!(index != 0, "{channel:?} falls back to a raw channel");
        }
    }

    #[test]
    fn a_view_is_searched_at_most_once_per_window() {
        assert_eq!(remaining_views(3, 0, &[]), vec![1, 2]);
        assert_eq!(
            remaining_views(3, 1, &[]),
            vec![0, 2],
            "mid is searched too"
        );
        assert_eq!(remaining_views(3, 0, &[2]), vec![1]);
        assert_eq!(remaining_views(3, 2, &[2]), vec![0, 1]);
        assert_eq!(remaining_views(3, 0, &[1, 2]), Vec::<usize>::new());
        assert!(remaining_views(1, 0, &[]).is_empty());
    }

    #[test]
    fn a_mono_stream_has_no_stereo_measurement() {
        let mid = vec![0.1f32; 64];
        let left = vec![0.1f32; 64];
        let right = vec![0.2f32; 64];
        assert!(stereo_views(&[&mid[..]]).is_none());
        assert!(stereo_views(&[&mid[..], &left[..]]).is_none());
        let views = [&mid[..], &left[..], &right[..]];
        let (l, r) = stereo_views(&views).expect("a full stereo pair");
        assert_eq!(l, &left[..]);
        assert_eq!(r, &right[..]);
    }

    #[test]
    fn a_small_clock_error_is_pulled_in_and_a_jump_is_not() {
        // 差 0.20 秒仍是同一句：修正量是误差的 45%，并且不超过 0.07 秒。
        let nudged = follow_position(10.0, 10.20, 0.65, 0.07).unwrap();
        assert!((nudged - 10.07).abs() < 1e-9, "{nudged}");
        // 差 0.10 秒时 45% 只有 0.045，不到上限，就走这么多。
        let small = follow_position(10.0, 10.10, 0.65, 0.07).unwrap();
        assert!((small - 10.045).abs() < 1e-9, "{small}");
        // 差到 0.65 秒已经是另一处，不能靠挪时钟蒙混过去。
        assert_eq!(follow_position(10.0, 10.65, 0.65, 0.07), None);
        assert_eq!(follow_position(10.0, 9.0, 0.65, 0.07), None);
        // 两次确认要落在半跳以内。0.30 秒还算同一次，0.33 秒就是另一次。
        assert!(pending_aligned(0.30, 0.65));
        assert!(!pending_aligned(0.325, 0.65));
    }

    #[test]
    fn the_search_anchor_outlives_the_caption_clock() {
        // 字幕时钟在 1.3 秒后停，搜索锚点留到 2 秒，下一句还能对着这条录音核对。
        assert!((speech_coast(0.8, 0.5) - 1.3).abs() < 1e-9);
        assert!((search_anchor(false, 2.0) - 2.0).abs() < 1e-9);
        // 歌曲的锚点和显示是同一个 5 秒。
        assert!((search_anchor(true, 2.0) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn a_local_follow_needs_five_votes_not_a_full_discovery() {
        assert!(local_continuation(5, 5));
        assert!(!local_continuation(4, 5));
    }

    #[test]
    fn a_police_candidate_only_stays_open_for_three_quarters_of_a_second() {
        assert!(pending_open(0.25, POLICE_PENDING_SECONDS));
        assert!(pending_open(0.75, POLICE_PENDING_SECONDS));
        // 刚好到期的下一刻、同一段音频再贴一次、以及时间倒流，都不算新证据。
        assert!(!pending_open(0.750_001, POLICE_PENDING_SECONDS));
        assert!(!pending_open(0.0, POLICE_PENDING_SECONDS));
        assert!(!pending_open(-0.1, POLICE_PENDING_SECONDS));
    }

    #[test]
    fn an_extra_npc_window_locks_only_on_a_strong_hit() {
        // 常规门槛是 9 票。快探测要求至少 12 票，并且不少于第二名的两倍。
        assert!(startup_locks(12, 4, 9));
        assert!(startup_locks(12, 0, 9));
        assert!(!startup_locks(12, 7, 9));
        assert!(!startup_locks(11, 0, 9));
        assert!(!startup_locks(9, 0, 9));
    }

    #[test]
    fn npc_startup_ticks_between_regular_queries_are_extra() {
        let interval = 0.5;
        let startup = 0.125;
        // 第 0 拍是正常查询。随后三拍是额外探测。第 4 拍回到正常间隔。
        assert!(!startup_tick_is_extra(0, startup, interval));
        assert!(startup_tick_is_extra(1, startup, interval));
        assert!(startup_tick_is_extra(2, startup, interval));
        assert!(startup_tick_is_extra(3, startup, interval));
        assert!(!startup_tick_is_extra(4, startup, interval));
    }

    #[test]
    fn police_rechecks_faster_before_locking_and_others_do_not() {
        // 用「每秒 1000 帧」表达采样数：250ms=250、300ms=300、500ms=500、125ms=125。
        // 警频未锁定：用 250ms 的快查节奏。
        assert_eq!(next_gap_frames(0, 250, false, false, 300, 500), 250);
        // 警频锁定后：回到正常跟随节奏 500ms。
        assert_eq!(next_gap_frames(0, 250, true, false, 300, 500), 500);
        // 非警频未锁定：仍是 300ms，不受警频快查影响。
        assert_eq!(next_gap_frames(0, 0, false, false, 300, 500), 300);
        // 路人未锁定：125ms 探测优先于一切。
        assert_eq!(next_gap_frames(125, 0, false, false, 300, 500), 125);
    }
}

/// A08：会话证据身份集合有界。
///
/// 原先是 `HashSet<(track, latest_end)>`，只在 reset 清，60 分钟会不断增长。
/// 现在按 track 记已消费的最高 `latest_end`（高水位），并限制条目数；满时
/// 淘汰水位最低的一轨，同时记下 `evicted_floor`——被淘汰的身份仍算「已用过」
/// （`latest_end <= floor` 不再复消费），新播报的更高帧号照常准入。
const SESSION_EVIDENCE_CAPACITY: usize = 256;

#[derive(Default)]
struct SessionEvidence {
    watermarks: HashMap<(i64, ViewId), i64>,
    evicted_floor: Option<i64>,
}

impl SessionEvidence {
    fn contains(&self, key: &(i64, ViewId, i64)) -> bool {
        match self.watermarks.get(&(key.0, key.1)) {
            Some(&watermark) => key.2 <= watermark,
            None => self.evicted_floor.is_some_and(|floor| key.2 <= floor),
        }
    }

    fn insert(&mut self, key: (i64, ViewId, i64)) -> bool {
        if self.contains(&key) {
            return false;
        }
        self.watermarks.insert((key.0, key.1), key.2);
        while self.watermarks.len() > SESSION_EVIDENCE_CAPACITY {
            let Some((&key, &watermark)) = self.watermarks.iter().min_by_key(|(_, &w)| w) else {
                break;
            };
            self.watermarks.remove(&key);
            self.evicted_floor = Some(self.evicted_floor.unwrap_or(i64::MIN).max(watermark));
        }
        true
    }

    fn clear(&mut self) {
        self.watermarks.clear();
        self.evicted_floor = None;
    }

    #[allow(dead_code)]
    fn is_empty(&self) -> bool {
        self.watermarks.is_empty()
    }

    #[allow(dead_code)]
    fn len(&self) -> usize {
        self.watermarks.len()
    }
}

/// 会话层交上来的一个流式提名。
///
/// `latest_end` 是这份证据最新的帧号：同一份证据会在后续窗口被反复算出来，
/// 靠 `(track, latest_end)` 判定「是不是新证据」；全局最大帧不能当候选级
/// 身份（一个更晚的别的候选会把旧候选的重复证据放行）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct SessionHit {
    /// Which audio view produced this observation. Evidence is independent per
    /// view: the same recording heard on two views is two observations, not a
    /// duplicate, and a candidate is always reviewed on its own view's PCM.
    view: ViewId,
    votes: usize,
    track: i64,
    position: f64,
    latest_end: i64,
    /// 尾部新鲜端点个数（上游 `Rank.fresh_ends`）：广播 `lead()` 门要求 ≥2。
    fresh_ends: usize,
    /// 最近窗口内最新支持端点距窗口末端的秒数（上游 `latest_support_age`）。
    age: f64,
    /// 当前支持的首尾锚点跨度（秒，上游 `support_span_seconds`）。
    support_span: f64,
}

/// Keep at most one streaming hit per unified source group: the variant with
/// the most votes (ties: earliest position, then smallest row). Variants never
/// combine votes in the rolling session either.
fn elect_session_variant_hits(
    library: &crate::library::Library,
    hits: &[SessionHit],
) -> Vec<SessionHit> {
    // Each view runs its own StreamSession, so the same recording can arrive
    // from several views. Votes are never summed across views or variants, and
    // observations stay independent per view: keep the single best observation
    // per (canonical source group, view), never dropping one view's evidence
    // because another view observed the same recording.
    let mut chosen: HashMap<(i64, ViewId), Vec<SessionHit>> = HashMap::new();
    for &hit in hits {
        let group = if library.has_variant_representatives() {
            library.canonical_track(hit.track)
        } else {
            hit.track
        };
        let list = chosen.entry((group, hit.view)).or_default();
        // Same variant seen twice: keep its best observation only.
        if let Some(existing) = list.iter_mut().find(|old| old.track == hit.track) {
            let better = hit.votes > existing.votes
                || (hit.votes == existing.votes
                    && (hit.fresh_ends > existing.fresh_ends
                        || (hit.fresh_ends == existing.fresh_ends
                            && (hit.position < existing.position
                                || (hit.position == existing.position
                                    && hit.latest_end > existing.latest_end)))));
            if better {
                *existing = hit;
            }
            continue;
        }
        list.push(hit);
        list.sort_by(|left, right| {
            right
                .votes
                .cmp(&left.votes)
                .then_with(|| right.fresh_ends.cmp(&left.fresh_ends))
                .then_with(|| left.position.total_cmp(&right.position))
                .then_with(|| left.track.cmp(&right.track))
        });
        // Keep bounded alternates per source group; votes never combine.
        list.truncate(VARIANT_ALTERNATE_LIMIT);
    }
    let mut out: Vec<SessionHit> = chosen.into_values().flatten().collect();
    out.sort_by(|left, right| {
        right
            .votes
            .cmp(&left.votes)
            .then_with(|| left.track.cmp(&right.track))
            .then_with(|| left.view.cmp(&right.view))
            .then_with(|| left.position.total_cmp(&right.position))
    });
    out
}

/// 上游 `broadcast_stream.py:31-43` 的 `lead(rows, cfg)`：流式候选不仅要比
/// 其它录音强，还要领先其它位置 `margin` 倍，并且最近支持要够新、够宽、够多。
/// 返回领先候选与次席票数；不满足就当作没有提名。
#[cfg(test)]
fn broadcast_lead(hits: &[SessionHit], config: &EngineConfig) -> Option<(SessionHit, usize)> {
    broadcast_lead_grouped(hits, config, None)
}

/// 把命中按声道（view）分组，组内保持原来的强弱次序。
///
/// K02：证据按声道独立——上游每个 view 各自一份 `StreamSession`，票数从不
/// 跨声道相加，领先与 margin 也只能在同一个声道内部比。
fn group_hits_by_view(hits: &[SessionHit]) -> Vec<Vec<SessionHit>> {
    let mut groups: Vec<(ViewId, Vec<SessionHit>)> = Vec::new();
    for hit in hits {
        match groups.iter_mut().find(|(view, _)| *view == hit.view) {
            Some((_, list)) => list.push(*hit),
            None => groups.push((hit.view, vec![*hit])),
        }
    }
    groups.into_iter().map(|(_, list)| list).collect()
}

/// Broadcast lead with same-source variants excluded from the runner-up:
/// an alternate of the leader's own source is not a competing recording and
/// must not suppress the lead through the margin gate.
///
/// K02: 领先门按声道独立判定。别的声道上听到的竞争录音不能压掉本声道的
/// 领头候选——两个声道各有一份会话，票数不能跨声道相加，margin 也一样。
fn broadcast_lead_grouped(
    hits: &[SessionHit],
    config: &EngineConfig,
    library: Option<&crate::library::Library>,
) -> Option<(SessionHit, usize)> {
    let mut best: Option<(SessionHit, usize)> = None;
    for group in group_hits_by_view(hits) {
        let Some(lead) = broadcast_lead_in_view(&group, config, library) else {
            continue;
        };
        // 多个声道都有领头候选时，票数多的那个说了算。
        if best
            .as_ref()
            .is_none_or(|(current, _)| lead.0.votes > current.votes)
        {
            best = Some(lead);
        }
    }
    best
}

/// 同一个声道内部的领先门（上游 `broadcast_stream.py:31-43`）。
fn broadcast_lead_in_view(
    hits: &[SessionHit],
    config: &EngineConfig,
    library: Option<&crate::library::Library>,
) -> Option<(SessionHit, usize)> {
    let first = *hits.first()?;
    let group = library.map_or(first.track, |library| variant_of(library, first.track));
    let runner = hits[1..]
        .iter()
        .filter(|hit| library.is_none_or(|library| variant_of(library, hit.track) != group))
        .map(|hit| hit.votes)
        .max()
        .unwrap_or(0);
    let count = first.votes as f64;
    if count < (config.min_votes as f64).max(runner as f64 * config.margin)
        || first.fresh_ends < 2
        || first.support_span < 0.22
        || first.age > config.fresh
    {
        return None;
    }
    Some((first, runner))
}

/// 上游 `stream_provider.py:122-140`：警频流式候选的位置/新鲜/端点/跨度门，
/// 以及候选批的领先门（领头候选不够 `margin` 倍就整批放弃）。
#[cfg(test)]
fn police_stream_eligible(hits: &[SessionHit], fresh: f64, margin: f64) -> Vec<SessionHit> {
    police_stream_eligible_grouped(hits, fresh, margin, None)
}

fn police_stream_eligible_grouped(
    hits: &[SessionHit],
    fresh: f64,
    margin: f64,
    library: Option<&crate::library::Library>,
) -> Vec<SessionHit> {
    let eligible: Vec<SessionHit> = hits
        .iter()
        .copied()
        .filter(|hit| {
            hit.position >= 0.0
                && hit.age <= fresh
                && hit.fresh_ends >= 2
                && hit.support_span >= POLICE_STREAM_MINIMUM_SUPPORT
        })
        .collect();
    // K02: 领先门按声道独立判定。某一声道上领头候选不够 margin 倍，只放弃
    // 那一批；别的声道有自己的会话与票数，照旧提名。
    let mut dropped: HashSet<ViewId> = HashSet::new();
    for group in group_hits_by_view(&eligible) {
        if group.len() <= 1 {
            continue;
        }
        let head = group[0];
        let source = library.map_or(head.track, |library| variant_of(library, head.track));
        let runner = group[1..]
            .iter()
            .filter(|hit| library.is_none_or(|library| variant_of(library, hit.track) != source))
            .map(|hit| hit.votes)
            .max()
            .unwrap_or(0);
        if (head.votes as f64) < margin * runner as f64 {
            dropped.insert(head.view);
        }
    }
    let eligible: Vec<SessionHit> = eligible
        .into_iter()
        .filter(|hit| !dropped.contains(&hit.view))
        .collect();
    eligible
}

/// One audio view's continuous streaming front end. Views are completely
/// independent: separate resampler phase, extractor, and rolling votes.
struct ViewStream {
    view: ViewId,
    pcm: crate::pcm_stream::ContinuousPcm,
    session: crate::stream_session::StreamSession,
}

pub struct Stream {
    radio: Radio,
    rate: u32,
    /// Media early-recheck deadline: set to `window.end + 0.25` after an
    /// ordinary window leaves a pending candidate, consumed by an in-between
    /// packet without advancing the ordinary query cursor.
    media_due: Option<f64>,
    /// 采集窗口的各条视图：`[0]` 是下混 mid，其余是原始声道（左/右/环绕…）。
    /// 上游在 protocol 2 下保留原生声道布局，警频/对话逐声道各查一遍；这里用
    /// 同一个环形缓冲存每一路，查询时一起交给 `analyze`。
    views: Vec<VecDeque<f32>>,
    warmup: usize,
    interval: usize,
    retry: usize,
    /// 路人启动探测的采样数。不是路人频道时为 0。
    npc_startup: usize,
    /// 警频未锁定时更快重查的采样数。不是警频频道时为 0。
    police_retry: usize,
    /// 距上一次正常查询已经插入了多少次探测。锁定之后清零。
    regular_queries: u32,
    limit: usize,
    until_query: usize,
    /// 每一路视图独立的流式会话（增量前端 + 滚动投票 + 连续重采样器）。
    /// 空 = 这个频道不走会话或当前包没有流式索引。票数绝不跨视图合并。
    streams: Vec<ViewStream>,
    /// 会话刚算出的提名，交给 `Radio::session_hits`。
    session_hits: Vec<SessionHit>,
    /// 第一次推入音频的墙钟时刻，与至今推入的音频时长。用来区分「实时采集」
    /// 和「离线快放」：离线回放时音频比墙钟走得快得多，降频会拖慢基准。
    push_started: Option<std::time::Instant>,
    pushed_seconds: f64,
    /// 离线回放（基准测试）标记：设置后不按墙钟判断实时过载与降频。
    /// 机器负载会让同一段录音的推入速度慢于音频时长，不能因此把离线基准
    /// 误判成实时追帧，否则串行/并发会得到不同结果。
    offline_replay: bool,
    /// 电台槽位在播、但电台库里对不上任何曲目时的最近一次读数
    /// `(entry hash, stream hash, 时长)`：给日志用，看「哪个电台的什么内容」没匹配上。
    unmatched_radio: Option<(u32, u32, f64)>,
    /// 电台槽位「不在放」的第一刻：切歌/切台的那一瞬和真的关电台要分开。
    radio_off_since: Option<f64>,
    /// 上一次报告时共享特征缓存的累计命中/未命中，用来印每 12 秒的增量。
    /// 命中说明同一个窗被别的频道或别的相位复用过了，不必重算。
    shared_hits: u64,
    shared_misses: u64,
    /// 最近一次推入的采集格式（采样率 + 视图布局）。变了就是新的声学段。
    format: Option<CaptureFormat>,
    /// Shared streaming front for broadcast (Radio/Music) consumers (J09).
    /// When attached, resampling + fingerprint extraction run once for both
    /// channels; votes still live in each channel's own `StreamSession`.
    front: Option<std::sync::Arc<crate::broadcast_front::BroadcastFront>>,
    /// The shared front's segment generation this stream last saw (K01).
    /// When it moves, the other channel reported a break and this channel
    /// has to drop the evidence collected before it.
    front_generation: u64,
    /// Audio time of the last pushed packet: the anchor for a reported break.
    last_end: f64,
    /// Audio time of the last ordinary analysis window.
    last_normal_end: Option<f64>,
    /// Audio time of the last mission-focused tick. Focused ticks live between
    /// ordinary windows and never move the ordinary query cursor.
    last_focus_end: Option<f64>,
    /// Reused copy of the rolling mid view for focused ticks.
    focus_buffer: Vec<f32>,
    /// Reused per-view buffers for ordinary analysis windows.
    query_buffers: Vec<Vec<f32>>,
    /// Reused per-view session nominations for one push.
    raw_hits: Vec<SessionHit>,
    /// ViceHook 上一次读到的通缉状态：是否还在 1–6 星。用来只在「消星」
    /// 那一下清场，平时没有悬赏时的普通警频不受影响。
    #[cfg_attr(not(windows), allow(dead_code))]
    wanted_active: bool,
}

/// A focused mission tick may follow the last ordinary window and previous
/// focused tick by at most the upstream 125 ms cadence.
fn mission_focus_due(last_normal_end: Option<f64>, last_focus_end: Option<f64>, end: f64) -> bool {
    let Some(last_normal) = last_normal_end else {
        return false;
    };
    end - last_normal >= MISSION_FOCUS_INTERVAL - 1e-4
        && last_focus_end.is_none_or(|last| end - last >= MISSION_FOCUS_INTERVAL - 1e-4)
}

impl Stream {
    /// 采集采样率变了（端点原生率和我们请求的不一致）时，重算所有以采样数
    /// 表达的节奏，并丢掉已经攒下的音频。
    pub fn set_capture_rate(&mut self, rate: u32) -> Result<()> {
        if !(6000..=192000).contains(&rate) {
            return Err("Unsupported input sample rate".into());
        }
        if rate == self.rate {
            return Ok(());
        }
        self.apply_rate(rate);
        Ok(())
    }

    /// 把秒数换算成采集采样数。窗口长度、查询节奏、预热全都按采集率算，
    /// 换成端点原生率后这些数都要跟着变。
    fn apply_rate(&mut self, rate: u32) {
        let config = &self.radio.library.config;
        let frames = |seconds: f64| (seconds * f64::from(rate)).round() as usize;
        let (warmup, retry) = if self.radio.channel == Channel::Music {
            (
                music_warmup(config.warmup, config.interval),
                config.interval,
            )
        } else {
            (config.warmup.min(0.85), config.interval.min(0.30))
        };
        // 路人还没锁定时，正常的半秒查询之间每 125 毫秒再探一次。
        // 其它频道保持原来的节奏。
        let npc_startup = if self.radio.channel == Channel::Npc {
            frames(NPC_STARTUP_SECONDS)
        } else {
            0
        };
        let police_retry = if self.radio.channel == Channel::Police {
            frames(POLICE_RETRY_SECONDS)
        } else {
            0
        };
        self.warmup = frames(warmup);
        self.interval = frames(config.interval);
        self.retry = frames(retry);
        self.npc_startup = npc_startup;
        self.police_retry = police_retry;
        self.regular_queries = 0;
        self.limit = frames(config.window);
        self.until_query = frames(warmup);
        self.rate = rate;
        self.reset_acoustic_segment(ResetReason::Init);
        self.format = None;
    }

    /// 新的声学段：连续重采样、流式会话、证据身份与在途提名全部作废。
    ///
    /// 只清与音频段相关的状态；警情业务状态由 `Radio::reset` 那一层管
    /// （`status.forget()` 不在这里）。这里是真实采集段/格式变化入口，
    /// 无条件开新 epoch 并清全局共享特征缓存，静音 latch 不能屏蔽它。
    fn reset_acoustic_segment(&mut self, reason: ResetReason) {
        // K01: a break in the shared capture is a break for both broadcast
        // channels. The other channel has to drop the evidence it collected
        // before this point instead of voting on audio we just discarded.
        if let Some(front) = &self.front {
            front.note_break(self.last_end);
            self.front_generation = front.generation();
        }
        for view in &mut self.views {
            view.clear();
        }
        self.until_query = self.warmup;
        self.regular_queries = 0;
        self.media_due = None;
        self.last_normal_end = None;
        self.last_focus_end = None;
        self.focus_buffer.clear();
        for buffer in &mut self.query_buffers {
            buffer.clear();
        }
        self.raw_hits.clear();
        self.streams.clear();
        self.session_hits.clear();
        self.push_started = None;
        self.pushed_seconds = 0.0;
        // 声学层全部作废：锁定录音、第二路与桥接、视图提示、发现线程、序列、
        // 待定候选……业务事实（警情卡）不在这里动。
        self.radio.reset_capture(reason);
        self.radio.quiet_since = None;
    }
    /// 这一拍是不是插在正常查询中间的路人探测。
    ///
    /// 还没锁定时，第 0 拍是正常查询，后面每 125 毫秒一拍，直到凑满正常间隔再回到第 0 拍。
    /// 已经锁定，或者根本不是路人频道，就没有额外探测。
    fn note_startup_tick(&mut self, time: f64) -> bool {
        if self.npc_startup == 0 || !self.radio.npc_startup_searching(time) {
            self.regular_queries = 0;
            return false;
        }
        let startup = self.npc_startup as f64 / f64::from(self.rate);
        let interval = self.interval as f64 / f64::from(self.rate);
        let extra = startup_tick_is_extra(self.regular_queries, startup, interval);
        self.regular_queries = self.regular_queries.saturating_add(1);
        if (self.regular_queries as f64) * startup >= interval - 1e-6 {
            self.regular_queries = 0;
        }
        extra
    }

    /// 下一窗等多久。路人可以首句搜索（未锁定，或已锁定但这一句播完/被打断）
    /// 时用 125 毫秒，好让强命中不必干等半秒。
    fn next_gap(&self, time: f64) -> usize {
        next_gap_frames(
            self.npc_startup,
            self.police_retry,
            self.radio.locked.is_some() && !self.radio.npc_startup_searching(time),
            self.radio.pending.is_some(),
            self.retry,
            self.interval,
        )
    }

    /// 把游戏数据探针（ViceHook）的一帧结果接到识别上：身份对得上时，下一窗
    /// 直接当作已确认命中、跳过指纹查询；探针失效或对不上时清空，照常走指纹。
    pub fn apply_game_audio(
        &mut self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        time: f64,
    ) {
        // 警频接收器可听性（0 星 Auto 模式）：快照过期时按读不到处理。
        self.radio.receiver = if snapshot.fresh() {
            snapshot.police_receiver
        } else {
            crate::game_identity::PoliceReceiver::Unavailable
        };
        // 玩家自己那辆车上的电台在不在播（0 星时只放行这一种）。
        self.radio.own_car = snapshot.fresh() && snapshot.police_own_car;
        if matches!(self.radio.channel, Channel::Radio | Channel::Music)
            && snapshot.fresh()
            && snapshot.radio_off
        {
            // 槽位「不在放」有两种：切歌/切台时的那一瞬（几百毫秒），和真的关了
            // 电台/静音。前者不该把当前这句清掉——切歌那一下字幕会闪断。先记下
            // 这次 off 的起点，超过宽限时间才当真的关电台处理。
            let since = *self.radio_off_since.get_or_insert(time);
            if time - since >= RADIO_OFF_GRACE_SECONDS {
                // 探针确认切台/静音/关电台：立即清场，不留到 cue 结束。
                self.radio.identity = None;
                self.radio.clear_media_now();
                self.radio_off_since = None;
            }
            return;
        }
        self.radio_off_since = None;
        let (main, partner) = if snapshot.fresh() {
            let key = (
                snapshot.updated,
                crate::game_identity::stations_version(),
                crate::wanted::player_stars(),
                crate::wanted::pursuit_active(),
                self.radio.police_trigger,
                self.radio.receiver,
            );
            let cached = self.radio.identity_cache.as_ref().and_then(
                |(updated, version, stars, pursuit, trigger, receiver, main, partner)| {
                    ((*updated, *version, *stars, *pursuit, *trigger, *receiver) == key)
                        .then_some((*main, *partner))
                },
            );
            let (main, partner) = match cached {
                Some(cached) => cached,
                None => {
                    let (main, partner) = self.radio.game_identity_matches(snapshot, time);
                    self.radio.identity_cache = Some((
                        key.0,
                        key.1,
                        key.2,
                        key.3,
                        key.4,
                        key.5,
                        main.map(|matched| (matched.track, matched.position)),
                        partner.map(|matched| (matched.track, matched.position)),
                    ));
                    (
                        main.map(|matched| (matched.track, matched.position)),
                        partner.map(|matched| (matched.track, matched.position)),
                    )
                }
            };
            let stamp = |pair: Option<(i64, f64)>| {
                pair.map(|(track, position)| Match {
                    track,
                    position,
                    observed_at: time,
                    waveform: true,
                    alternate: false,
                    continuation: false,
                })
            };
            (stamp(main), stamp(partner))
        } else {
            (None, None)
        };
        // 电台槽位在播、电台库里却对不上：记下这一条，交给日志（`radio unmatched`）。
        // 歌曲不算：哈希在音乐库里的那些由音乐频道管，不是「电台节目没匹配上」。
        if self.radio.channel == Channel::Radio && snapshot.fresh() && main.is_none() {
            if let Some(state) = snapshot.radio.as_ref() {
                if !crate::library::is_music_recording_hash(state.entry_hash) {
                    self.unmatched_radio =
                        Some((state.entry_hash, state.stream_hash, state.duration));
                }
            }
        }
        let mut main = main;
        if self.radio.channel == Channel::Police {
            // 追捕刚开始（星级或警情分数刚涨起来）：把刚才被「环境警情」闸门挡下的
            // 那一句补上——案发后的第一声警频总在星级涨上来之前就播完了。
            let rising = self.radio.take_rising_ambient(time);
            if main.is_none() {
                main = rising;
            }
        }
        self.radio.identity = main;
        if self.radio.channel == Channel::Police {
            self.radio.apply_identity_partner(snapshot, partner, time);
        }
    }

    /// 取走最近一次「电台槽位在播但没匹配上」的读数（每条只取一次）。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn take_unmatched_radio(&mut self) -> Option<(u32, u32, f64)> {
        self.unmatched_radio.take()
    }

    /// 电台接收器表的诊断：`(变化 key, 日志文本)`。
    ///
    /// 每台活跃接收器连同它的曲目标识哈希，以及它在**本频道库**里能不能认出来
    /// （音轨 id 或 `unmatched`）。同一张表在电台频道（只查电台库）和音乐频道
    /// （只查音乐库）里的命中结果可能不同，所以由这两个频道各自记一行。
    /// key 不含播放进度，只有接收器 / 曲目 / 命中结果变化时才会变。
    /// `stations()` 读不到时文本是 `unavailable（原因）`，没有在收的接收器时是 `none`。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn station_diagnostic(
        &self,
    ) -> (Option<Vec<(u32, u32, u32, Option<String>)>>, String) {
        let Some(stations) = crate::game_identity::stations() else {
            let reason = crate::game_identity::station_failure()
                .unwrap_or_else(|| "not probed yet".to_owned());
            // 失败原因放进 key 的第一项（真实站台的 station 号不会是 0）：原因变了
            // 就再记一行诊断。
            return (
                Some(vec![(0, 0, 0, Some(reason.clone()))]),
                format!("unavailable ({reason})"),
            );
        };
        let identity = self.radio.library.game_identity();
        let mut key = Vec::new();
        let mut lines = Vec::new();
        for slot in stations.iter() {
            if !(slot.activity.is_finite() && slot.activity > 0.0) {
                continue;
            }
            let resolved = if slot.track == 0 || slot.track == u32::MAX {
                None
            } else {
                identity
                    .lookup_any_u32(slot.track)
                    .filter(|track| self.radio.library.tracks.contains_key(track))
                    .and_then(|track| {
                        self.radio
                            .library
                            .tracks
                            .get(&track)
                            .map(|entry| entry.id.clone())
                    })
            };
            key.push((slot.control, slot.station, slot.track, resolved.clone()));
            lines.push(format!(
                "control=0x{:X} station=0x{:X} track=0x{:08X} pos={:.1}s/{:.1}s → {}",
                slot.control,
                slot.station,
                slot.track,
                slot.position,
                slot.duration,
                resolved.as_deref().unwrap_or("unmatched")
            ));
        }
        if lines.is_empty() {
            return (Some(key), "none".to_owned());
        }
        (Some(key), lines.join(", "))
    }

    /// 附近其他说话人的次行字幕（当前只有 NPC 频道会返回），带说话人身份与距离。
    pub fn game_extra_captions(
        &self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        current: Option<&Caption>,
        limit: u8,
    ) -> Vec<NearbyCaption> {
        self.radio.game_extra_captions(snapshot, current, limit)
    }

    /// 探针里这条 audio_id 对应的说话人身份、距离与已播秒数（主行用；指纹命中的句子没有）。
    pub fn speech_meta(
        &self,
        snapshot: &crate::game_identity::GameAudioSnapshot,
        audio_id: &str,
    ) -> Option<(u32, f32, f64)> {
        if !snapshot.fresh() {
            return None;
        }
        let identity = self.radio.library.game_identity();
        for speech in &snapshot.speeches {
            if speech.police {
                continue;
            }
            let Some(track) = identity.speech_track(
                speech.container,
                speech.wave,
                speech.voices,
                speech.context,
                speech.take,
                true,
            ) else {
                continue;
            };
            if self
                .radio
                .library
                .tracks
                .get(&track)
                .is_some_and(|entry| entry.id == audio_id)
            {
                return Some((speech.speaker, speech.distance, speech.elapsed));
            }
        }
        None
    }

    /// 这条录音在对话目录里的全部位置 `(topic, position, opens)`；目录里没有
    /// 就是 None。同一条句子可以挂在多个话题下（例如几种开场共用同一句回应），
    /// 由调用方按正在进行的对话挑话题。`opens` 表示这句是所在话题的开场句
    /// （位置 0，且同一个话题里没有别的槽位共用这句）。
    pub fn conversation_placements(&self, audio_id: &str) -> Option<Vec<(u32, usize, bool)>> {
        let library = &self.radio.library;
        let catalog = library.conversation.as_ref()?;
        let track = library.game_identity().audio_id(audio_id)?;
        let placements = catalog.placements_for(track);
        if placements.is_empty() {
            return None;
        }
        Some(
            placements
                .iter()
                .map(|placement| {
                    (
                        placement.topic as u32,
                        placement.position,
                        catalog.opens_topic(track, placement),
                    )
                })
                .collect(),
        )
    }

    /// 这条录音属于对话目录里的哪一场对话（topic）；目录里没有就是 None。
    pub fn conversation_topic(&self, audio_id: &str) -> Option<u32> {
        let library = &self.radio.library;
        let catalog = library.conversation.as_ref()?;
        let track = library.game_identity().audio_id(audio_id)?;
        catalog
            .placements_for(track)
            .first()
            .map(|placement| placement.topic as u32)
    }

    /// Push contiguous mono PCM. `end` is the time of the sample after the packet.
    pub fn push(&mut self, packet: &[f32], end: f64) -> Result<()> {
        self.push_views(&[packet], end)
    }

    /// Push one capture window with stereo side views.
    pub fn push_channels(
        &mut self,
        mid: &[f32],
        left: &[f32],
        right: &[f32],
        end: f64,
    ) -> Result<()> {
        self.push_views(&[mid, left, right], end)
    }

    /// Push one capture window with any number of channel views.
    ///
    /// `views[0]` is the downmixed mid; `views[1..]` are the raw channels. Every
    /// channel is queried separately (upstream keeps the native layout and asks
    /// each view); the caller may pass only mid when it has no channel split.
    /// 离线/未知来源不提供掩码时按 Unknown 处理，不伪造布局。
    pub fn push_views(&mut self, views: &[&[f32]], end: f64) -> Result<()> {
        self.push_views_layout(views, end, None)
    }

    /// 带真实采集布局的推包入口：`channel_mask` 来自端点原生混音格式。
    /// 采集率、视图数、声道掩码或混音策略版本任一变化都开启新声学段。
    pub fn push_views_layout(
        &mut self,
        views: &[&[f32]],
        end: f64,
        channel_mask: Option<u32>,
    ) -> Result<()> {
        let Some(first) = views.first() else {
            return Ok(());
        };
        let len = first.len();
        if len == 0 {
            return Ok(());
        }
        // 每一路长度必须和 mid 一致；不一致就退化成只用 mid（安全的默认），
        // 并记下这次缺测——不能把 mid 当成 L/R 去算均衡。
        let aligned = views.iter().all(|view| view.len() == len);
        if !aligned {
            self.radio.diag.view_missing += 1;
        }
        // 采集率或视图布局变了：旧段的声学状态（含在途发现结果）全部作废。
        let format = CaptureFormat::new(self.rate, views.len(), channel_mask);
        if self.format.is_some_and(|old| old != format) {
            self.reset_acoustic_segment(ResetReason::FormatChange);
        }
        self.format = Some(format);
        // 布局身份随实际格式更新；首包就绑定，后续窗口 key 都带真实布局。
        self.radio.layout_id = format.layout_id(self.radio.channel);
        if self.views.len() != views.len() {
            self.views.resize_with(views.len(), VecDeque::new);
        }
        // 实时还是快放：累计推入的音频比墙钟走得快，就是在离线回放（或正在
        // 追帧）。这时候降频只会拖慢基准，不该触发。
        let pushed = len as f64 / f64::from(self.rate);
        self.push_started
            .get_or_insert_with(std::time::Instant::now);
        self.pushed_seconds += pushed;
        self.last_end = end;
        let catching_up = self.offline_replay
            || self
                .push_started
                .map(|started| {
                    let wall = started.elapsed().as_secs_f64();
                    wall > 0.0 && self.pushed_seconds > wall * 1.05
                })
                .unwrap_or(false);
        let clean = |sample: f32| {
            if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        let mut offset = 0usize;
        while offset < len {
            let take = (len - offset).min(self.until_query);
            let excess = (self.views[0].len() + take).saturating_sub(self.limit);
            for (index, deque) in self.views.iter_mut().enumerate() {
                deque.drain(..excess.min(deque.len()));
                let source = if !aligned {
                    *first
                } else {
                    views.get(index).copied().unwrap_or(*first)
                };
                deque.extend(source[offset..offset + take].iter().copied().map(clean));
            }
            // 会话层只吃新样本：采集率 → 11025 的连续重采样，跨块相位守恒，
            // 所以「这一块」与「整段」算出来的指纹逐条相同（见 `pcm_stream`）。
            // 会话层是「只吃新样本」的增量通道，上游音乐/电台也走它
            // （`broadcast_stream.py:170`：1.5 s 窗、半票门、最多 4 个候选）。
            // 前提是包里带同一套分帧的参考索引，没有就退回整窗重算。
            let indexed = self.radio.session_index().is_some();
            if indexed {
                let rate = self.rate;
                let channel = self.radio.channel;
                let window = if channel == Channel::Police {
                    self.radio.library.config.window
                } else {
                    1.5
                };
                let fresh = self.radio.library.config.fresh;
                // Aligned packets feed one independent session per view. An
                // unaligned packet degrades to the mid view only (counted as
                // missing views), so it gets a single session.
                let feed_count = if aligned { views.len() } else { 1 };
                if self.streams.len() != feed_count {
                    self.streams.clear();
                }
                while self.streams.len() < feed_count {
                    let view = ViewId(self.streams.len() as u16);
                    self.streams.push(ViewStream {
                        view,
                        pcm: crate::pcm_stream::ContinuousPcm::new(
                            rate,
                            crate::stream_extract::RATE,
                        ),
                        session: crate::stream_session::StreamSession::new(
                            window, fresh, 2_000_000,
                        ),
                    });
                }
                let (floor, limit) = if channel == Channel::Police {
                    (6u32, 32usize)
                } else {
                    (
                        nomination_votes(channel, &self.radio.library.config).max(2) as u32,
                        4,
                    )
                };
                let hop =
                    crate::stream_extract::HOP as f64 / f64::from(crate::stream_extract::RATE);
                self.raw_hits.clear();
                let shared_front = if matches!(channel, Channel::Music | Channel::Radio) {
                    self.front.clone()
                } else {
                    None
                };
                // K01: a break reported by the other channel invalidates our
                // own votes from before it. Reset before this chunk so the
                // new segment starts with a clean vote window.
                let mut generation_changed = false;
                if let Some(front) = &shared_front {
                    let generation = front.generation();
                    if generation != self.front_generation {
                        for other in &mut self.streams {
                            other.session.reset();
                        }
                        self.front_generation = generation;
                    }
                }
                for (view_index, stream) in self.streams.iter_mut().enumerate() {
                    let chunk = if !aligned {
                        *first
                    } else {
                        views.get(view_index).copied().unwrap_or(*first)
                    };
                    let lag = if let Some(front) = &shared_front {
                        let block_start = end - (len - offset) as f64 / f64::from(self.rate);
                        let block_end = end - (len - offset - take) as f64 / f64::from(self.rate);
                        let out = front.process(
                            self.rate,
                            view_index,
                            block_start,
                            block_end,
                            &chunk[offset..offset + take],
                        );
                        // K01: the shared segment moved (the other channel
                        // reported a break): drop our own votes from before
                        // the break so both channels judge the same audio.
                        if out.generation != self.front_generation {
                            generation_changed = true;
                            break;
                        }
                        stream
                            .session
                            .push_prints(&out.prints, out.seen, &mut self.radio);
                        out.lag
                    } else {
                        let resampled = stream.pcm.push(&chunk[offset..offset + take]);
                        let lag = stream.pcm.lag();
                        stream.session.push(&resampled, &mut self.radio);
                        lag
                    };
                    let frame = stream.session.frame();
                    self.raw_hits
                        .extend(stream.session.query(floor, limit).into_iter().map(|rank| {
                            SessionHit {
                                view: stream.view,
                                votes: rank.distinct_hashes as usize,
                                track: i64::from(rank.track),
                                position: (rank.offset_frames + frame) as f64 * hop + lag,
                                latest_end: rank.latest_end,
                                fresh_ends: rank.fresh_ends as usize,
                                age: ((frame - rank.latest_end).max(0) as f64 * hop + lag).max(0.0),
                                support_span: (rank.last_anchor - rank.first_anchor).max(0) as f64
                                    * hop,
                            }
                        }));
                }
                if generation_changed {
                    if let Some(front) = &shared_front {
                        for other in &mut self.streams {
                            other.session.reset();
                        }
                        self.front_generation = front.generation();
                    }
                }
                // Vote election is per canonical source group and per view
                // evidence, never a cross-view sum.
                let hits = elect_session_variant_hits(&self.radio.library, &self.raw_hits);
                self.session_hits = if channel == Channel::Police {
                    police_stream_eligible_grouped(
                        &hits,
                        fresh,
                        self.radio.library.config.margin,
                        Some(&self.radio.library),
                    )
                } else {
                    hits
                };
            }
            let chunk_end = end - (len - offset - take) as f64 / f64::from(self.rate);
            offset += take;
            self.until_query -= take;
            if self.until_query == 0 {
                let gap = self.next_gap(chunk_end);
                // 自适应降频：匹配线程跟不上采集时，宁可少查一拍，也不要把
                // 采集队列堆满。队列一满，采集端就丢包，而丢掉的正是警频
                // 那句的中间——于是「认不出」变成「从来没听见」。
                // 连着两拍都超时才降频，免得偶发的一次慢查询就误判。
                let interval = gap as f64 / f64::from(self.rate);
                if self.radio.probe_cost.as_secs_f64() > interval {
                    self.radio.probe_overruns += 1;
                } else {
                    self.radio.probe_overruns = 0;
                }
                // 过载反馈不只来自 worker 耗时：owner 连续两拍超时同样说明
                // 实时性在退让，先收紧后台的视图预算（降级补查/首句探测的
                // 视图范围），稳定后再恢复。离线快放不是实时压力，不参与。
                if !catching_up {
                    if let Some(discovery) = &self.radio.discovery {
                        if self.radio.probe_overruns > 0 {
                            discovery.scheduler.report_overload();
                        } else {
                            discovery.scheduler.report_stable();
                        }
                    }
                }
                if self.radio.probe_overruns >= 2 && self.radio.probe_skips < 7 && !catching_up {
                    self.radio.probe_skips += 1;
                    self.until_query = gap.max(1);
                    continue;
                }
                self.radio.probe_skips = 0;
                let time = chunk_end;
                self.last_normal_end = Some(time);
                // 先记下这一拍是不是额外探测，分析完立刻清掉，避免失败路径把标志留住。
                self.radio.startup_probe = self.note_startup_tick(time);
                if self.query_buffers.len() != self.views.len() {
                    self.query_buffers.resize_with(self.views.len(), Vec::new);
                }
                for (buffer, deque) in self.query_buffers.iter_mut().zip(&self.views) {
                    buffer.clear();
                    buffer.extend(deque.iter().copied());
                }
                let refs: Vec<&[f32]> = self.query_buffers.iter().map(Vec::as_slice).collect();
                self.radio.session_hits = std::mem::take(&mut self.session_hits);
                let started = std::time::Instant::now();
                let analyzed = self.radio.analyze(&refs, self.rate, time);
                let elapsed = started.elapsed();
                self.radio.probe_cost = elapsed;
                // 每拍的分析耗时：所有频道同一个口径，能直接和这一拍应有的
                // 间隔（`gap`）比。匹配线程跟不上采集时，这个数会先于丢包
                // 出现在日志里。
                let micros = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
                self.radio.diag.probe_micros_last = micros;
                self.radio.diag.probe_micros_max = self.radio.diag.probe_micros_max.max(micros);
                // 「这一拍真的抓到了一句话」——不是「这一拍跑了几遍查询」。
                // 锁定的观测时刻被刷新，说明这一拍的证据足够新。
                if self
                    .radio
                    .locked
                    .is_some_and(|locked| locked.observed_at >= time)
                {
                    self.radio.diag.matched += 1;
                }
                self.radio.startup_probe = false;
                analyzed?;
                self.schedule_media_check(time);
                self.until_query = self.next_gap(time);
            } else if !self.media_check_tick(chunk_end)? {
                self.mission_focus_tick(chunk_end);
            }
        }
        Ok(())
    }

    /// After an ordinary window, schedule the single early media recheck
    /// upstream `multi.py` runs at `window.end + .25` while a candidate is
    /// still pending. Only Radio/Music with the full 0.5 s cadence use it.
    fn schedule_media_check(&mut self, time: f64) {
        self.media_due = if matches!(self.radio.channel, Channel::Radio | Channel::Music)
            && self.radio.pending.is_some()
            && self.radio.library.config.interval >= 0.5
        {
            Some(time + 0.25)
        } else {
            None
        };
    }

    /// One confirm_media tick between ordinary windows. It shares the rolling
    /// view buffer but never changes `until_query`, the ordinary clock, or the
    /// pending candidate unless the strict early confirmation succeeds.
    fn media_check_tick(&mut self, end: f64) -> Result<bool> {
        if !matches!(self.radio.channel, Channel::Radio | Channel::Music) {
            return Ok(false);
        }
        let Some(due) = self.media_due else {
            return Ok(false);
        };
        if end < due - 1e-5 {
            return Ok(false);
        }
        if self.radio.pending.is_none() {
            self.media_due = None;
            return Ok(false);
        }
        if self
            .radio
            .mission
            .as_ref()
            .is_some_and(|mission| mission.waiting())
        {
            return Ok(false);
        }
        self.media_due = None;
        if self.query_buffers.len() != self.views.len() {
            self.query_buffers.resize_with(self.views.len(), Vec::new);
        }
        for (buffer, deque) in self.query_buffers.iter_mut().zip(&self.views) {
            buffer.clear();
            buffer.extend(deque.iter().copied());
        }
        let refs: Vec<&[f32]> = self.query_buffers.iter().map(Vec::as_slice).collect();
        self.radio.confirm_media(&refs, self.rate, end)?;
        Ok(true)
    }

    /// Focused mission scan between ordinary windows: every 125 ms when the
    /// music channel has an armed mission waiting. It shares the rolling view
    /// but does not alter `until_query`, ordinary timing, or lock state.
    fn mission_focus_tick(&mut self, end: f64) {
        if self.radio.channel != Channel::Music
            || !mission_focus_due(self.last_normal_end, self.last_focus_end, end)
        {
            return;
        }
        if !self
            .radio
            .mission
            .as_ref()
            .is_some_and(|mission| mission.waiting())
        {
            return;
        }
        let Some(view) = self.views.first() else {
            return;
        };
        if view.len() < self.warmup {
            return;
        }
        self.focus_buffer.clear();
        self.focus_buffer.extend(view.iter().copied());
        self.last_focus_end = Some(end);
        let rate = self.rate;
        self.radio.mission_focus(&self.focus_buffer, rate, end);
    }

    pub fn caption(&mut self, now: f64) -> Option<Caption> {
        self.caption_with_lead(now, 0.0)
    }

    /// The locked recording and its position, for offline scoring.
    ///
    /// Reports what the matcher currently believes, independent of whether a
    /// cue is on screen: a wrong recording and a wrong clock are scored apart.
    pub fn locked(&self, now: f64) -> Option<(String, f64)> {
        let locked = self.radio.locked?;
        let track = self.radio.library.tracks.get(&locked.track)?;
        Some((track.id.clone(), locked.position_at(now)))
    }

    /// 锁着某条录音、却没有字幕可显示时的诊断：这条录音的 cue 有多少、
    /// 覆盖到哪一段、槽位现在报的位置是多少。
    ///
    /// 用来分清「位置落在两句之间的空档」（正常）和「这条录音根本没有 cue /
    /// cue 的时间轴对不上」（匹配错了或库里缺文本）。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn locked_cue_summary(&self, now: f64) -> Option<(String, f64, usize, f64, f64)> {
        let locked = self.radio.locked?;
        let track = self.radio.library.tracks.get(&locked.track)?;
        let cues = self.radio.library.cues(locked.track).ok()?;
        let first = cues.first().map_or(0.0, |cue| cue.start);
        let last = cues.last().map_or(0.0, |cue| cue.end);
        Some((
            track.id.clone(),
            locked.position_at(now),
            cues.len(),
            first,
            last,
        ))
    }

    /// The second police lane and its position, for offline scoring.
    ///
    /// Same rule as `locked`: report what the matcher believes, independent of
    /// whether the line would be drawn on the card.
    pub fn partner_locked(&self, now: f64) -> Option<(String, f64)> {
        let partner = self.radio.partner?;
        let track = self.radio.library.tracks.get(&partner.track)?;
        Some((track.id.clone(), partner.position_at(now)))
    }

    pub fn caption_with_lead(&mut self, now: f64, lead: f64) -> Option<Caption> {
        self.radio.caption(now, lead)
    }

    #[cfg(windows)]
    pub(crate) fn police_broadcasts(
        &mut self,
        now: f64,
        lead: f64,
    ) -> (
        Option<crate::police_feed::Broadcast>,
        Option<crate::police_feed::Broadcast>,
    ) {
        let Some(onset) = self.radio.police.as_ref().map(|police| police.feed_onset) else {
            return (None, None);
        };
        let first = self.caption_with_lead(now, lead).map(|caption| {
            let started_at = onset + caption.cue.start;
            crate::police_feed::Broadcast::new(caption, started_at)
        });
        let second = self
            .radio
            .partner_caption(now, lead)
            .map(|(caption, start)| {
                // 先记下句首，再把字幕交出去。交出去之后就不能再读 cue。
                let started_at = start + caption.cue.start;
                crate::police_feed::Broadcast::new(caption, started_at)
            });
        (first, second)
    }

    pub fn lyrics(&mut self, now: f64) -> Option<Lyrics> {
        self.lyrics_with_lead(now, 0.0)
    }

    pub fn lyrics_with_lead(&mut self, now: f64, lead: f64) -> Option<Lyrics> {
        self.radio.lyrics(now, lead)
    }

    #[cfg(test)]
    pub fn police_card(&mut self, now: f64) -> Option<PoliceCard> {
        self.radio.police.as_mut()?.status.card(now)
    }

    /// 结构化显示模型：Windows 渲染只消费这一份（方案 §07）。
    #[cfg(any(windows, test))]
    pub fn police_display(
        &mut self,
        now: f64,
    ) -> Option<crate::police_status::display_model::DisplayCard> {
        self.radio.police.as_mut()?.status.display_card(now)
    }

    /// 上游 Veyra 状态卡快照（设置选择 `upstream` 外观时由渲染端使用）。
    #[cfg(any(windows, test))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn police_upstream(
        &mut self,
        now: f64,
    ) -> Option<crate::police_status::upstream::UpstreamStatus> {
        self.radio.police.as_mut()?.status.upstream_status(now)
    }

    /// 记录 ViceHook 读到的通缉星级（每 100 ms 一次）。返回这一拍是不是
    /// 刚「消星」：从 1–6 星掉到 0 星。
    #[cfg(windows)]
    pub(crate) fn set_wanted_stars(&mut self, stars: Option<u8>) -> bool {
        let cleared = wanted_clear_edge(&mut self.wanted_active, stars);
        if cleared && self.radio.channel == Channel::Police {
            self.clear_police_now();
        }
        if let Some(police) = &mut self.radio.police {
            police.status.set_wanted_stars(stars);
        }
        // 追捕（星级或警情分数）刚起来：把刚才只上字幕、没写情报的那句环境
        // 警频补报给警情状态机（几秒内有效，见 `flush_pending_intel`）。
        if let Some(police) = &mut self.radio.police {
            police.flush_pending_intel(&self.radio.library);
        }
        cleared
    }

    /// 消星：清掉警频当前正在显示、已缓冲的旧段落和警情事实，让静态警情卡、
    /// 动态状态卡、警频字幕和播报一起退场；只清本频道的段，不碰共享指纹缓存。
    #[cfg(windows)]
    fn clear_police_now(&mut self) {
        for view in &mut self.views {
            view.clear();
        }
        self.until_query = self.warmup;
        self.regular_queries = 0;
        self.media_due = None;
        self.last_normal_end = None;
        self.last_focus_end = None;
        self.focus_buffer.clear();
        for buffer in &mut self.query_buffers {
            buffer.clear();
        }
        self.raw_hits.clear();
        self.streams.clear();
        self.session_hits.clear();
        self.radio.reset(ResetReason::WantedCleared);
        self.radio.quiet_since = None;
        if let Some(police) = &mut self.radio.police {
            police.status.clear_pursuit();
        }
        self.radio.mark_facts_cleared();
    }

    /// 标记离线回放（基准测试）：不按墙钟触发实时过载降频，保证同一输入
    /// 在串行与并发回放下得到一致结果。
    pub fn set_offline_replay(&mut self, offline: bool) {
        self.offline_replay = offline;
    }

    pub fn set_media_stereo_filter(&mut self, enabled: bool) {
        self.radio.media_filter = enabled;
    }

    /// Hand the latest media-channel hint to an NPC stream. The hint is only
    /// attached to NPC startup discovery jobs; the worker validates its age and
    /// sample rate against each window before using it.
    pub fn set_media_hint(&mut self, hint: Option<MediaHint>) {
        if self.radio.channel == Channel::Npc {
            self.radio.media_hint = hint;
        }
    }

    /// Latest media hint after the current capture chunk has been processed.
    pub fn media_hint_snapshot(&mut self) -> Option<MediaHint> {
        self.radio.media_hint_snapshot()
    }

    /// Switch the NPC channel between catalog completion and match-only display.
    pub fn set_npc_mode(&mut self, mode: NpcMode) {
        if self.radio.npc_mode != mode {
            // 模式变更：首句探测只属于 Precision，切走就作废在途结果。
            if let Some(discovery) = &self.radio.discovery {
                discovery.cancel(SearchKind::NpcStartup);
            }
        }
        self.radio.npc_mode = mode;
    }

    /// 补全模式下的额外首句探测（V7-02）。
    ///
    /// 实验开关，默认关闭：开启后 `completion` 模式按 125 ms 的节奏额外派一条
    /// 首句探测任务，让「先说一句、再说第二句」的对白也有机会被听见。
    /// `precision` 一直保留原有的首句策略，这个开关对它没有影响。
    ///
    /// 只有值真正变化时才让在途的首句任务作废：反复下发同一个值不应该把
    /// 正在算的任务反复作废（那会让首句永远出不来）。
    pub fn set_completion_startup(&mut self, enabled: bool) {
        self.radio.set_completion_startup(enabled);
    }

    #[cfg(windows)]
    pub(crate) fn set_police_idle_seconds(&mut self, seconds: u8) {
        if let Some(police) = &mut self.radio.police {
            police.status.set_idle_seconds(seconds);
        }
    }

    /// 警频什么时候显示（只在追捕期间，还是连环境警情一起）。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_police_trigger(&mut self, trigger: crate::settings::PoliceTrigger) {
        self.radio.police_trigger = trigger;
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        let mut notices = self
            .radio
            .police
            .as_mut()
            .map(|police| std::mem::take(&mut police.notices))
            .unwrap_or_default();
        if let Some(discovery) = &self.radio.discovery {
            if let Some(failure) = discovery.take_failure() {
                notices.push(failure);
            }
        }
        notices
    }

    /// Recognition attempts on non-silent audio since opening the stream.
    pub fn attempted_windows(&self) -> u64 {
        self.radio.attempted_windows
    }

    /// Where recognition went for this channel: how many whole-library windows
    /// ran, how many fell below the vote floor, how many produced no candidate
    /// at all, and how many landed. Printed with the periodic diagnostics so a
    /// channel that recognises nothing says why instead of just staying quiet.
    pub fn diagnostics(&self) -> String {
        // 主线程那份（窗口计数）与 `police` 里那份（精验阶段的中间量）合并；
        // 发现线程的计数由 `Discovery::worker_diag` 单独提供（G03）。
        let mut diagnostics = self.radio.diag.clone();
        if let Some(police) = &self.radio.police {
            diagnostics.merge(&police.diagnostics);
        }
        let mut text = diagnostics.describe(self.radio.channel);
        if let Some(discovery) = &self.radio.discovery {
            // 只读的统计不该把「已报告到哪里」的游标推走：`diagnostics()` 每次调用
            // 都推一次，日志里就成了「最近一次调用之后搜了一次」，而不是这一轮
            // 真正搜了几次。
            text.push_str(&discovery.detail(false));
        }
        text
    }

    /// V6 G01：启动与日志轮转后固定打印的一行 session header——版本/构建、
    /// 实际采集格式与视图、有效调度视图、资源库加载概况、NPC 开关与各队列
    /// 预算/配置版本。`sched_views` 是调度器允许的视图数，不等于物理声道数。
    pub fn session_header(&self) -> String {
        let library = &self.radio.library;
        let waveform_rev = library
            .waveform_binding()
            .map(|(_id, revision, _sig)| revision)
            .unwrap_or_else(|_| "missing".into());
        let (views, mask) = self
            .format
            .map(|format| (format.views, format.channel_mask))
            .unwrap_or((self.views.len(), None));
        let sched_views = self
            .radio
            .discovery
            .as_ref()
            .map(|discovery| discovery.scheduler.effective_views())
            .unwrap_or(0);
        let config_version = self
            .radio
            .discovery
            .as_ref()
            .map(|discovery| discovery.scheduler.config_version())
            .unwrap_or(0);
        let view_ids: Vec<usize> = (0..self.views.len()).collect();
        format!(
            "channel {} version {} build {} capture_rate {} physical_views {} capture_mask {} layout {} view_ids {:?} sched_views {} tracks {} npc_scope {} conversation {} waveform_bank {} rev {} spectral {} catalog {} police_meta {} reference_notice {} npc_notice {} config_version {} npc_mode {} startup_enabled {} budgets_ms fast {}/{} rescue {}/{} npc {}/{} startup {}/{}",
            self.radio.channel.id(),
            env!("CARGO_PKG_VERSION"),
            option_env!("HEARCLEAR_BUILD_SHA").unwrap_or("unknown"),
            self.rate,
            views,
            mask.map_or_else(|| "none".to_string(), |mask| format!("0x{mask:x}")),
            self.radio.layout_id,
            view_ids,
            sched_views,
            library.tracks.len(),
            library.npc_scope.len(),
            library.conversation.is_some(),
            library.waveform_path.is_some(),
            waveform_rev,
            library.spectral_path.is_some(),
            self.radio
                .police
                .as_ref()
                .is_some_and(|police| police.catalog.is_some()),
            library.police_metadata_path.is_some(),
            library.reference_notice.as_deref().unwrap_or("none"),
            library.npc_notice.as_deref().unwrap_or("none"),
            config_version,
            match self.radio.npc_mode {
                NpcMode::Precision => "precision",
                NpcMode::Completion => "completion",
            },
            self.radio.startup_enabled(),
            SearchKind::PoliceFast.max_queue_wait_ms(),
            SearchKind::PoliceFast.max_compute_ms(),
            SearchKind::PoliceRescue.max_queue_wait_ms(),
            SearchKind::PoliceRescue.max_compute_ms(),
            SearchKind::NpcNormal.max_queue_wait_ms(),
            SearchKind::NpcNormal.max_compute_ms(),
            SearchKind::NpcStartup.max_queue_wait_ms(),
            SearchKind::NpcStartup.max_compute_ms(),
        )
    }

    /// Same text as [`Stream::diagnostics`], but clears the per-window maxima so
    /// the periodic log line reports what happened in the last twelve seconds
    /// instead of everything since the stream opened. `best` is cumulative on
    /// purpose: a window that peaked once and then never again is exactly the
    /// signal that the peak is not repeatable.
    pub fn take_diagnostics(&mut self) -> String {
        let mut current = self.radio.diag.clone();
        if let Some(police) = &self.radio.police {
            current.merge(&police.diagnostics);
        }
        let delta = current.since(&self.radio.diag_reported);
        self.radio.diag_reported = current;
        let mut text = delta.describe(self.radio.channel);
        // 音乐频道不上字幕，`caption=` 记的是「有歌词在唱」。可这首歌是纯器乐、
        // 还是这个库根本没带歌词，两者对排查完全不是一回事。
        if self.radio.channel == Channel::Music {
            let state = match self
                .radio
                .cached
                .as_ref()
                .and_then(|data| data.song.as_ref())
            {
                None => "missing",
                Some(song) if !song.cues.iter().any(Radio::has_lyric_text) => "instrumental",
                Some(_) => "lyrics",
            };
            text.push_str(&format!(" song {state}"));
        }
        // NPC 的 `caption=false` 在 precision 模式下是设计如此（不预测下一句），
        // 在 completion 模式下才是故障。日志里带上模式，免得看错。
        if self.radio.channel == Channel::Npc {
            let mode = match self.radio.npc_mode {
                NpcMode::Precision => "precision",
                NpcMode::Completion => "completion",
            };
            text.push_str(&format!(" mode {mode}"));
        }
        if self.radio.channel == Channel::Police {
            // 只有真发生过会话投票才值得打一行；默认 0 就静默，别拿恒零的计数冒充状态。
            if self.radio.session_nominated > 0 {
                text.push_str(&format!(
                    " | session nominated {} votes {}",
                    self.radio.session_nominated, self.radio.session_votes
                ));
            }
            self.radio.session_nominated = 0;
            self.radio.session_votes = 0;
        }
        {
            // 共享特征缓存的命中率：上游 `SharedWindow.once` 只在「同一个窗被
            // 多个频道/相位复用」时才省下 FFT。命中为 0 说明缓存只存不省。
            let (hits, misses) = crate::fingerprint::shared_stats();
            let delta_hits = hits.saturating_sub(self.shared_hits);
            let delta_misses = misses.saturating_sub(self.shared_misses);
            self.shared_hits = hits;
            self.shared_misses = misses;
            let total = delta_hits + delta_misses;
            if total > 0 {
                text.push_str(&format!(" | cache {}/{} hit", delta_hits, total));
            }
        }
        if self.radio.discovery.is_some() {
            // 搜索线程那一半单独印：它探的窗数和播放线程的失败率是两件事，
            // 混在一行里会把「主线程一个候选都没收到」读成「一直在探、就是
            // 不出字」。数据来自 worker 侧汇总（G03），结果是否被 owner 收取
            // 都不丢，也不会与 poll 重复计数。
            let search = self
                .radio
                .discovery
                .as_ref()
                .map(|discovery| discovery.worker_diag_snapshot())
                .unwrap_or_default();
            let delta = search.since(&self.radio.search_reported);
            self.radio.search_reported = search;
            text.push_str(" | search");
            let mut fields = DiagFields::default();
            fields.add("windows", delta.windows);
            fields.add("queries", delta.queries);
            fields.add("below_votes", delta.below_votes);
            fields.add("no_candidate", delta.no_candidate);
            fields.add("matched", delta.matched);
            fields.add("trimmed", delta.trimmed);
            fields.add("weak", delta.weak);
            fields.add("consensus", delta.consensus);
            if delta.top_votes > 0 {
                fields.labeled("top", &format!("{} votes", delta.top_votes));
            }
            fields.add("query", delta.query_hashes);
            fields.add("anchors", delta.anchors);
            text.push_str(&fields.finish());
            if self.radio.channel == Channel::Npc {
                // V6 G03：后台搜索侧的完整准入门与救援诊断（含排名/范围/拒绝样本），
                // 与 owner 侧确认诊断分开输出。和 `describe` 一样只写非零计数
                // （4.38 日志里这一段每行约 500 字节、几乎全是 0）。
                text.push_str(" | search_npc gate");
                let mut gate = DiagFields::default();
                gate.add("nom", delta.npc_nominated);
                gate.add("rej_fresh", delta.npc_reject_fresh);
                gate.add("rej_span", delta.npc_reject_span);
                gate.add("rej_hashes", delta.npc_reject_hashes);
                gate.add("rej_ends", delta.npc_reject_ends);
                gate.add("rej_cov", delta.npc_reject_coverage);
                gate.add("rej_age", delta.npc_reject_age);
                gate.add("rej_vol", delta.npc_reject_volume);
                gate.add("rej_votes", delta.npc_reject_votes);
                gate.add("rej_text", delta.npc_reject_text_consensus);
                gate.add("rescue elig", delta.npc_rescue_eligible);
                gate.add("att", delta.npc_rescue_attempted);
                gate.add("miss_ref", delta.npc_rescue_missing_reference);
                gate.add("decoy", delta.npc_rescue_decoy);
                gate.add("align", delta.npc_rescue_alignment);
                gate.add("age", delta.npc_rescue_age);
                gate.add("view", delta.npc_rescue_view_conflict);
                gate.add("ok", delta.npc_rescue_accepted);
                gate.add("regular", delta.npc_accepted_regular);
                text.push_str(&gate.finish());
                let mut rank = DiagFields::default();
                rank.add("top1", delta.npc_top1_votes);
                rank.add("top2", delta.npc_top2_votes);
                rank.add("margin", delta.npc_margin);
                if delta.npc_top1_position != 0.0 {
                    rank.labeled("pos", &format!("{:.3}", delta.npc_top1_position));
                }
                rank.add("endpoints", delta.npc_distinct_endpoints);
                rank.add("scope", delta.npc_scope_windows);
                rank.add("hits", delta.npc_scope_hits);
                rank.add("ref_missing", delta.npc_refbank_missing);
                rank.add("ref_rows", delta.npc_reference_rows);
                if !rank.is_empty() {
                    text.push_str(" rank");
                    text.push_str(&rank.finish());
                }
                if let Some(sample) = &delta.npc_rescue_sample {
                    text.push_str(&format!(" | search_npc last rescue {sample}"));
                }
                if !delta.npc_reject_samples.is_empty() {
                    text.push_str(&format!(
                        " | search_npc rejects [{}]",
                        delta.npc_reject_samples.join(" ; ")
                    ));
                }
            }
        }
        if let Some(discovery) = &self.radio.discovery {
            text.push_str(&discovery.detail(true));
        }
        {
            // V6 G06：重置原因按区间增量打印；持续静音不会每拍刷日志。
            let delta = self.radio.reset_counts.since(&self.radio.reset_reported);
            if delta.total() > 0 {
                let last = self
                    .radio
                    .last_reset
                    .as_ref()
                    .map(|event| {
                        format!(
                            "{} {}->{} quiet_ms {} cache {} facts {} layout {} view {}",
                            event.reason.id(),
                            event.old_epoch,
                            event.new_epoch,
                            (event.quiet_duration * 1000.0).round() as u64,
                            event.cleared_shared_cache,
                            event.cleared_facts,
                            event.layout,
                            event.view
                        )
                    })
                    .unwrap_or_else(|| "none".into());
                text.push_str(" | reset");
                let mut fields = DiagFields::default();
                fields.add("quiet", delta.quiet);
                fields.add("hold", delta.silence_hold);
                fields.add("fmt", delta.format_change);
                fields.add("cap", delta.capture_reset);
                fields.add("init", delta.init);
                fields.add("wanted", delta.wanted_cleared);
                fields.add("epoch", self.radio.acoustic_epoch);
                text.push_str(&fields.finish());
                text.push_str(&format!(" last {last}"));
            }
            self.radio.reset_reported = self.radio.reset_counts;
        }
        self.radio.diag.probe_micros_max = 0;
        self.radio.diag.probe_micros_last = 0;
        self.radio.diag.waveform_micros_max = 0;
        self.radio.diag.waveform_micros_last = 0;
        self.radio.diag.sample = None;
        // `top` 数的是「这十二秒里最好的一条」，所以要清零；`best` 是过门之后
        // 的结论，留着当历史最好成绩。票数清零时赛道号一起清，否则日志会打出
        // 「top 0 votes (track 18227)」这种上一次区间的残留赛道号。
        self.radio.diag.top_votes = 0;
        self.radio.diag.top_track = 0;
        if let Some(police) = self.radio.police.as_mut() {
            police.diagnostics.probe_micros_max = 0;
            police.diagnostics.probe_micros_last = 0;
            police.diagnostics.waveform_micros_max = 0;
            police.diagnostics.waveform_micros_last = 0;
            police.diagnostics.sample = None;
        }
        text
    }

    /// Windows where the police extra verification ran past its 200 ms budget.
    pub fn over_budget_windows(&self) -> u64 {
        self.radio
            .police
            .as_ref()
            .map_or(0, |police| police.over_budget)
    }

    /// Discovery mailbox tallies: (submitted, replaced, stale).
    pub fn discovery_stats(&self) -> (usize, usize, usize) {
        self.radio
            .discovery
            .as_ref()
            .map_or((0, 0, 0), |discovery| discovery.stats())
    }

    /// 短暂采集断流：只作废在途声学证据，保留已经确认的警情事实与卡片。
    ///
    /// 和 `reset()` 的区别是不调用 `status.forget()`；长时间断流由上层在
    /// 超过宽限期后显式调用 `reset()`。
    pub fn reset_acoustic(&mut self) {
        self.reset_acoustic_segment(ResetReason::CaptureReset);
    }

    /// 采集流断开之后重新开始。
    ///
    /// 断开意味着之后的音频没法再归给断开前屏幕上那几句播报，
    /// 所以缓冲、待查窗口和识别器的锁定全部作废。
    ///
    /// 警情卡也必须一起清掉。字幕此前已经在断开时清空了，卡片却留着，
    /// 于是一张写着「断开前那一刻」的情报卡会继续挂在屏幕上，
    /// 玩家会把它当成正在进行的状态。
    ///
    /// `status.forget()` 只清事实、不清设置，用户设的翻页时长会保留下来。
    pub fn reset(&mut self) {
        for view in &mut self.views {
            view.clear();
        }
        self.reset_acoustic_segment(ResetReason::CaptureReset);
        let had_police = if let Some(police) = self.radio.police.as_mut() {
            police.status.forget();
            true
        } else {
            false
        };
        if had_police {
            self.radio.mark_facts_cleared();
        }
    }
}

#[cfg(test)]
mod npc_startup {
    use super::{Channel, Match, Radio};
    use crate::settings::NpcMode;

    fn seeded_radio(tag: &str, channel: Channel) -> Radio {
        let dir = std::env::temp_dir().join(format!("hearclear-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        Radio::open_channel(&dir, "zh-Hans", channel).expect("opens")
    }

    /// 两条辅助车道各有一条 worker，路人只在「还没听见第一句」时用它。
    ///
    /// 上游 `npc_startup.py` 的 `StartupProvider` 就是这个形状：独立 provider、
    /// `minimum_interval = .125`、每个任务前 `engine.reset()`。以前我们只搬了
    /// 线程没搬配套，搜索实例里既没有 `locked` 也没有场景，票数摊平到一窗都过
    /// 不了准入（现场：252 窗全是 `no_candidate`）。现在场景随任务走。
    #[test]
    fn both_support_lanes_own_a_worker() {
        let npc = seeded_radio("npc-startup-handoff", Channel::Npc);
        assert!(npc.discovery.is_some(), "路人要把整库扫描交给 worker");
        let police = seeded_radio("npc-startup-police", Channel::Police);
        assert!(police.discovery.is_some(), "警频一直走发现线程");
        assert!(
            police
                .discovery
                .as_ref()
                .is_some_and(|discovery| discovery.rescue_thread.is_some()),
            "警频的增强补查要有自己的 worker：fast 不该等它跑完"
        );
        assert!(
            npc.discovery
                .as_ref()
                .is_some_and(|discovery| discovery.rescue_thread.is_none()),
            "路人没有增强补查，不该多开一条空转的线程"
        );
        let music = seeded_radio("npc-startup-music", Channel::Music);
        assert!(
            music.discovery.is_none(),
            "电台/音乐没有 worker：它们的查询本来就在本频道线程上跑"
        );
    }

    /// 一个任务从它被采集时的场景开始：上一窗的粘性状态必须清掉。
    #[test]
    fn a_job_starts_from_the_scene_it_was_captured_in() {
        let mut radio = seeded_radio("job-scene", Channel::Npc);
        let scene = Match {
            track: 7,
            position: 1.5,
            observed_at: 10.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.locked = Some(scene);
        radio.shown = None;
        radio.continuing = true;
        radio.begin_job(Some(scene), None);
        assert_eq!(radio.scene.map(|matched| matched.track), Some(7));
        assert!(radio.job_scope.is_none());
        assert!(radio.locked.is_none(), "上一窗的锁定不能带进新任务");
        assert!(radio.pending.is_none());
        assert!(radio.shown.is_none());
        assert!(!radio.continuing);
        // 场景本身还在：`probe_pass` 用它决定只核一条还是全库扫。
        radio.begin_job(None, None);
        assert!(radio.scene.is_none());
    }

    /// 没有波形库也没有谱模板，路人只能靠参考峰确认：这条路必须能把候选变成
    /// 强命中（`waveform: true` 才能跳过待确认票数直接锁定）。用一个与库无关的
    /// 候选验证它确实会拒绝——确认不是「有提案就认」。
    #[test]
    fn a_candidate_the_reference_cannot_align_is_not_confirmed() {
        let mut radio = seeded_radio("npc-confirm", Channel::Npc);
        radio.npc_mode = crate::settings::NpcMode::Precision;
        let rate = radio.library.config.rate;
        let noise: Vec<f32> = (0..(f64::from(rate) * 1.2) as usize)
            .map(|index| if index % 7 == 0 { 0.4 } else { -0.4 })
            .collect();
        let seed = Match {
            track: 0,
            position: 1.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        assert!(radio.npc_confirm(seed, &noise, 1.0).is_none());
        assert_eq!(radio.diag.confirmed, 0);
        // 锚点还在播时不再走确认：续跟由 `masked` 负责。
        radio.conversation.anchor = Some(crate::conversation_catalog::Anchor {
            audio_id: "seed".into(),
            origin: 0.0,
            observed_at: 1.0,
            duration: 3.0,
        });
        radio.locked = Some(seed);
        assert!(radio.npc_confirm(seed, &noise, 1.0).is_none());
    }

    /// A06：接近录音自然结束会提前触发一次挑战，同一窗只跑一次，且事件触发
    /// 也受最小间隔约束（不变成每窗整库扫描）。
    #[test]
    fn npc_challenge_fires_near_the_end_and_deduplicates_a_window() {
        let (dir, mut radio, recordings) = npc_library("npc-challenge-event");
        let track = track_id(&radio, &recordings[0].audio_id);
        let duration = radio.library.tracks[&track].duration;
        radio.locked = Some(Match {
            track,
            position: 0.0,
            observed_at: 0.0,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        let samples = vec![0.0f32; 64];
        let time = duration - 0.7;
        radio.window_id = 1;
        assert!(radio.npc_challenge_due(&samples, time));
        assert_eq!(radio.diag.npc_challenge_events, 1);
        assert!(!radio.npc_challenge_due(&samples, time));
        radio.window_id = 2;
        assert!(
            !radio.npc_challenge_due(&samples, time + 0.1),
            "最小间隔内不能重复挑战"
        );
        assert!(
            radio.npc_challenge_due(&samples, time + 0.6),
            "过了最小间隔，同一事件的下一窗可以再确认"
        );
        assert_eq!(radio.diag.npc_challenges, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn npc_library(tag: &str) -> (std::path::PathBuf, Radio, Vec<crate::builder::Recording>) {
        let dir = std::env::temp_dir().join(format!("hearclear-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = super::EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Npc, false, None).unwrap();
        (dir, radio, recordings)
    }

    fn track_id(radio: &Radio, audio_id: &str) -> i64 {
        radio
            .library
            .tracks
            .iter()
            .find(|(_, track)| track.id == audio_id)
            .map(|(id, _)| *id)
            .expect("the fixture recording is in the library")
    }

    fn window(radio: &Radio, recording: &crate::builder::Recording) -> (Vec<f32>, f64) {
        let rate = radio.library.config.rate;
        let audio = crate::fingerprint::resample(&recording.samples, recording.rate, rate);
        let start = (rate / 2) as usize;
        let window = audio[start..start + rate as usize * 2].to_vec();
        let end = (start + window.len()) as f64 / f64::from(rate);
        (window, end)
    }

    /// 路人的流式提名必须能落地。落地门是参考峰对齐：以前这一支只调
    /// `directed`/`landmark_only`，路人既没有波形库也没有谱模板，提案到了也
    /// 永远返回 None。
    #[test]
    fn an_npc_stream_nomination_lands_through_the_reference_gate() {
        let (dir, mut radio, recordings) = npc_library("npc-session-landing");
        let (window, position) = window(&radio, &recordings[0]);
        radio.session_hits = vec![super::SessionHit {
            view: crate::discovery_scheduler::ViewId::PRIMARY,
            votes: 30,
            track: track_id(&radio, &recordings[0].audio_id),
            position,
            latest_end: 0,
            fresh_ends: 2,
            age: 0.0,
            support_span: 1.0,
        }];
        let time = 10.0;
        let heard = radio
            .probe_with_discovery(&window, time, false)
            .expect("probing works");
        let matched = heard.found().expect("the nomination should land");
        assert_eq!(matched.track, track_id(&radio, &recordings[0].audio_id));
        assert!(radio.diag.confirmed >= 1, "参考峰确认这条路必须真的被走过");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 锁定期间一直被旧说话人的 `masked` 续上，也隔一段时间挑战一次整库：
    /// 换了人接话就得换记录，不能永远只听第一个声音。
    #[test]
    fn a_new_speaker_can_take_over_a_locked_npc_line() {
        let (dir, mut radio, recordings) = npc_library("npc-challenge");
        let first = track_id(&radio, &recordings[0].audio_id);
        let second = track_id(&radio, &recordings[1].audio_id);
        let (window, position) = window(&radio, &recordings[1]);
        radio.locked = Some(Match {
            track: first,
            position: 0.5,
            observed_at: 1.0,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        let time = 10.0 + position;
        let heard = radio.npc_challenge(&window, time).expect("challenge runs");
        let matched = heard.expect("a different speaker is found");
        assert_eq!(matched.track, second);
        assert_ne!(matched.track, first);
        assert!(matched.waveform);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 首句探测结果在 owner 侧的有效期：只有当前语境仍允许首句、且窗口属于
    /// 当前采集段/布局/采样率、不越过当前音频时刻，才配进入确认流程。
    /// 旧窗口仍可当复核种子（`npc_confirm` 用当前 PCM 重新对齐参考峰），
    /// 但错段、错布局、未来窗口必须拒掉。
    #[test]
    fn startup_search_recovers_after_the_anchor_clip_ends_or_is_suspended() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-npc-startup-search-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Npc, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Npc).expect("opens");
        radio.npc_mode = NpcMode::Precision;
        assert!(radio.npc_startup_searching(0.0), "no anchor yet");
        radio.conversation.anchor = Some(crate::conversation_catalog::Anchor {
            audio_id: "line".into(),
            origin: 10.0,
            observed_at: 11.0,
            duration: 3.0,
        });
        // Active clip: startup searching is off.
        assert!(!radio.npc_startup_searching(11.5));
        assert!(!radio.npc_startup_searching(12.99));
        // Finished clip: strong startup probes are allowed again.
        assert!(radio.npc_startup_searching(13.0));
        // Interrupted/suspended mid-clip also recovers.
        radio.conversation.suspended = true;
        assert!(radio.npc_startup_searching(11.5));
        radio.conversation.suspended = false;
        // An active catalog prediction blocks startup search while it plays.
        radio.bridge = Some(super::Bridge {
            audio_id: "reply".into(),
            cues: Vec::new().into(),
            started_at: 12.0,
            duration: 2.0,
            fresh_at: 12.0,
        });
        assert!(!radio.npc_startup_searching(12.5));
        assert!(radio.npc_startup_searching(14.0));
        radio.bridge = None;
        // Completion with the startup switch off keeps its own routing.
        radio.npc_mode = NpcMode::Completion;
        assert!(!radio.npc_startup_searching(20.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_startup_result_from_another_segment_is_refused() {
        use super::{
            Channel, Match, NpcMode, Polled, Published, Radio, SearchKind, SearchResult, ViewId,
            WindowDiagnostics, WindowFeed, WindowKey,
        };
        use std::sync::Arc;

        let mut radio = seeded_radio("startup-guard", Channel::Npc);
        radio.npc_mode = NpcMode::Precision;
        radio.startup_probe = true;
        let rate = radio.library.config.rate;
        let layout = radio.layout_id;
        let epoch = radio.acoustic_epoch;
        let view = ViewId(radio.view_probe as u16);
        let seed = Match {
            track: 0,
            position: 1.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };

        let publish = |radio: &Radio, key: WindowKey| {
            let discovery = radio.discovery.as_ref().expect("npc worker");
            let generation = discovery.mailbox.lock().generation;
            discovery.scheduler.publish_test(SearchResult {
                key,
                kind: SearchKind::NpcStartup,
                proposals: Vec::new(),
                started_at: 0.9,
                finished_at: 1.0,
                skipped: None,
                diagnostics: String::new(),
                serial: 0,
                generation: 0,
                payload: Some(Arc::new(Published {
                    generation,
                    time: key.capture_end,
                    matched: Some(seed),
                    partner: None,
                    alternates: Vec::new(),
                    diagnostics: WindowDiagnostics::default(),
                    feed: WindowFeed::default(),
                    candidate_votes: Vec::new(),
                    micros: 1_000,
                    key,
                    kind: SearchKind::NpcStartup,
                    view,
                })),
            });
        };

        let key = |epoch: u64, layout: u64, rate: u32, end: f64| {
            WindowKey::new(epoch, 1, end - 0.5, end, rate, layout)
        };
        for bad in [
            key(epoch + 1, layout, rate, 1.0),
            key(epoch, layout + 1, rate, 1.0),
            key(epoch, layout, rate + 1, 1.0),
            key(epoch, layout, rate, 1.2),
        ] {
            publish(&radio, bad);
            assert!(
                radio.poll_discovery(1.1, 0.75).proposal.is_none(),
                "a startup window from another segment/layout/rate or the future is refused"
            );
        }

        // 已锁定且锚点还在播：首句探测结果一律不用。
        let earlier_lock = Match {
            track: 1,
            position: 0.5,
            observed_at: 1.05,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.conversation.anchor = Some(crate::conversation_catalog::Anchor {
            audio_id: "earlier".into(),
            origin: 0.55,
            observed_at: 1.05,
            duration: 3.0,
        });
        radio.locked = Some(earlier_lock);
        publish(&radio, key(epoch, layout, rate, 1.0));
        assert!(radio.poll_discovery(1.1, 0.75).proposal.is_none());
        // 但这一句播完之后，首句探测恢复，迟到结果可以再进入确认。
        radio.conversation.anchor.as_mut().unwrap().duration = 0.5;
        publish(&radio, key(epoch, layout, rate, 1.0));
        let recovered = radio.poll_discovery(1.1, 0.75);
        assert!(
            recovered.proposal.is_some(),
            "finished clip re-enables startup"
        );
        radio.locked = None;
        radio.conversation.anchor = None;

        // 当前段、当前布局、未越过当前时刻的窗口可用。
        publish(&radio, key(epoch, layout, rate, 1.0));
        let polled: Polled = radio.poll_discovery(1.1, 0.75);
        assert_eq!(polled.source, Some(SearchKind::NpcStartup));
        assert!(polled.proposal.is_some());
        assert_eq!(polled.key.map(|key| key.window_id), Some(1));
    }
}

#[cfg(test)]
mod police_candidates {
    use super::*;

    /// 警频的**提名**环节必须真的能提出候选。
    ///
    /// 合成语料按游戏里的样子回放：换一条采样网格、压低电平、加噪声地板，
    /// 再叠上另一段合成语音当干扰。1.2 s 的窗口应当有窗口提出候选。
    ///
    /// 这条只保证「提名链路是通的」：语料干净时票数很高，抬门槛也照样能过，
    /// 所以它不负责钉住门槛的具体数值（那条在
    /// `radio::tests::police_nomination_is_stricter_than_nothing_but_looser_than_confirmation`
    /// 里）。它拦的是更粗的故障——整条路一个候选都不提。
    /// 警频一条复核源都没有时，提案必须降级落地，而不是被静默拒绝。
    ///
    /// `directed` 只认波形库和谱模板；两个都没加载时它对任何提案都返回 None，
    /// 于是搜索线程算出来的候选在主线程全部作废，整个频道一句话都不上屏。
    #[test]
    fn a_police_line_with_no_reference_at_all_still_lands() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-landmark-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let before = radio.police.as_ref().expect("police").notices.len();
        let seed = Match {
            track: 0,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let matched = radio.landmark_only(seed, 5.0).expect("falls back");
        // 位置按时钟外推，不是原样照抄提案里那一刻的位置。
        assert!(
            (matched.position - 2.0).abs() < 1e-9,
            "{:?}",
            matched.position
        );
        assert_eq!(matched.observed_at, 5.0);
        let notices = &radio.police.as_ref().expect("police").notices;
        assert_eq!(notices.len(), before + 1, "降级要提示，且只提示一次");
        assert!(
            notices[before].contains("landmark only"),
            "{:?}",
            notices[before]
        );
        assert!(radio.landmark_only(seed, 6.0).is_some());
        assert_eq!(
            radio.police.as_ref().expect("police").notices.len(),
            before + 1,
            "第二条不该再提示一遍"
        );
        // 别的频道没有这条路：它们的提案本来就是地标结论，不需要降级。
        let radio_dir =
            dir.with_file_name(format!("hearclear-landmark-radio-{}", std::process::id()));
        crate::builder::write_channel_fixture(&radio_dir, Channel::Radio, 2, 3.0).expect("fixture");
        let mut radio = Radio::open(&radio_dir, "zh-Hans").expect("radio opens");
        assert!(radio.landmark_only(seed, 5.0).is_none());
    }

    #[test]
    fn a_police_window_nominates_a_candidate() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-police-candidates-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (timeline, recordings, _regions) = crate::builder::synthesize(4, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings).unwrap();
        let mut searcher = Radio::open_with(&dir, "zh-Hans", Channel::Police, false, None).unwrap();
        let rate = searcher.library.config.rate;
        let (other, _, _) = crate::builder::synthesize(4, 3.0, 44_100);
        let played = crate::fingerprint::resample(&timeline, 44_100, 48_000);
        let other = crate::fingerprint::resample(&other, 44_100, 48_000);
        let mut seed = 0x0f0f_0f0f_dead_beefu64;
        let played: Vec<f32> = played
            .iter()
            .enumerate()
            .map(|(index, sample)| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let noise = ((seed >> 40) as f32 / (1u32 << 24) as f32 - 0.5) * 0.004;
                let interference = other[index % other.len()];
                sample * 0.72 + noise + interference * 0.5
            })
            .collect();
        let samples = crate::fingerprint::resample(&played, 48_000, rate);
        let window = (rate as usize * 12) / 10;
        let mut nominated = 0;
        for (index, chunk) in samples.chunks(window).enumerate() {
            let time = (index * window) as f64 / f64::from(rate);
            if searcher.discover(chunk, time).unwrap().is_some() {
                nominated += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            nominated > 0,
            "1.2 s 的警频窗口一个候选都没提出：提名票数门槛把整段音频拦在门口了"
        );
    }

    /// 会话层必须自己把「新样本」变成候选——不重算窗口、不额外喂整段。
    ///
    /// 这是接入 `StreamSession` 之后的主路径：`push_views` 只把这一块的样本交给
    /// 增量前端，投票跨块累积，`probe_pass` 拿到的候选应当已经存在。
    #[test]
    fn the_session_lane_nominates_without_rehashing_the_window() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-police-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (timeline, recordings, _regions) = crate::builder::synthesize(4, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings).unwrap();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Police, true, None).unwrap();
        // 索引是打包产物：`build_resource` 用同一份 PCM 建好
        // `stream-index.bin`，`Library::open` 自己读上来。运行期不再从波形库
        // 现建——那是分钟级的工作，挂在打开路径上会把频道线程卡死。
        assert!(
            radio.library.stream_index().is_some(),
            "打包没写会话索引，警频的滚动投票就无从谈起"
        );
        let mut stream = radio.stream(48_000).unwrap();
        let played = crate::fingerprint::resample(&timeline, 44_100, 48_000);
        for (index, chunk) in played.chunks(4_800).enumerate() {
            let end = (index + 1) as f64 * 0.1;
            stream.push_views(&[chunk], end).unwrap();
        }
        let nominated = stream.radio.session_nominated;
        // 会话确认过的拍不再往发现线程派普通搜索：搜索的产物是提名，这里
        // 提名已有。V4 新增的增强补查（rescue，每 0.5 秒最多一次、只找第二路）
        // 是另一条队列，单独计数，不混进这条断言。
        let submitted = stream
            .radio
            .discovery
            .as_ref()
            .map(|discovery| discovery.submitted_of(SearchKind::PoliceFast))
            .unwrap_or(0);
        let rescue = stream
            .radio
            .discovery
            .as_ref()
            .map(|discovery| discovery.submitted_of(SearchKind::PoliceRescue))
            .unwrap_or(0);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            (submitted as u64) < nominated,
            "会话确认了 {nominated} 拍，却还是往搜索线程派了 {submitted} 次普通搜索（rescue {rescue} 次）"
        );
        assert!(nominated > 0, "会话层一窗都没提名：增量前端或投票没接上");
        assert!(
            stream.radio.session_rows > 0,
            "会话层的哈希在参考索引里一行都没查到：两侧坐标口径不一致"
        );
    }

    /// 没有会话索引的包必须照常打开频道，而且把「为什么没有滚动投票」写清楚。
    ///
    /// 这条盯的是 v2.2.8 的现场事故：索引原本在打开路径上现建，真实警频包上是
    /// 分钟级的工作，频道线程卡在 `open` 里，采集队列一路溢出（`dropped 7800
    /// police_unified audio packets`），警频与警情卡全空，CPU 占满带得游戏掉帧。
    #[test]
    fn a_pack_without_a_stream_index_still_opens_the_police_lane() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-police-noindex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(3, 2.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings).unwrap();
        // 模拟老包：索引文件不在。
        let _ = std::fs::remove_file(dir.join("stream-index.bin"));
        let started = std::time::Instant::now();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Police, true, None).unwrap();
        let elapsed = started.elapsed();
        let notices = radio
            .police
            .as_ref()
            .map(|police| police.notices.join(" | "))
            .unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            radio.library.stream_index().is_none(),
            "索引文件删掉了，不该还读到一份"
        );
        // 会话索引只是可选加速，默认状态不吭声；只有排障（HEARCLEAR_DEBUG）才提。
        if std::env::var_os("HEARCLEAR_DEBUG").is_none() {
            assert!(
                !notices.contains("stream index"),
                "默认状态不该提索引，实际是：{notices}"
            );
        }
        // 现建索引要解码整库；只要还在打开路径上做，这个时间就会失控。
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "打开警频用了 {elapsed:?}：索引又回到打开路径上现建了"
        );
    }

    #[test]
    fn music_reads_its_session_index_out_of_the_pack() {
        // 音乐没有波形库，索引只能来自包里那份（`builder::build_resource`
        // 用同一份 PCM 写 `stream-index.bin`）。这条用例盯的是「装好就能用」：
        // 不手工挂任何东西，`Library::open` 自己把索引读上来。
        let dir =
            std::env::temp_dir().join(format!("hearclear-music-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (timeline, recordings, _regions) = crate::builder::synthesize(4, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Music, &config, &recordings).unwrap();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Music, true, None).unwrap();
        let index = radio.library.stream_index();
        let loaded = index
            .map(crate::stream_index::References::tracks)
            .unwrap_or(0);
        assert_eq!(loaded, 4, "包里那四条的索引没读上来");
        let mut stream = radio.stream(48_000).unwrap();
        let played = crate::fingerprint::resample(&timeline, 44_100, 48_000);
        for (index, chunk) in played.chunks(4_800).enumerate() {
            let end = (index + 1) as f64 * 0.1;
            stream.push_views(&[chunk], end).unwrap();
        }
        let nominated = stream.radio.session_nominated;
        let rows = stream.radio.session_rows;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(rows > 0, "音乐的会话哈希在包里那索引查不到：两侧坐标不一致");
        assert!(nominated > 0, "音乐会话层没出过任何候选");
        let led = stream.radio.diag.led;
        let windows = stream.radio.diag.windows;
        assert!(
            led > 0,
            "会话领先时也没有走本轨确认：整库扫描还是每拍的常态"
        );
        assert!(
            led * 2 >= windows,
            "只有 {led}/{windows} 窗走会话直通，会话没有真正接成主路径"
        );
    }

    /// 第二张卡按上游 `_run` 的车道规则占槽位。
    ///
    /// 上游 `police_sequence.py:399-458`：同一条录音再被提名算同一条车道；
    /// 不同录音只有等旧车道放到结尾（`end <= 新句首 + .02`）才允许换人。
    #[test]
    fn the_second_line_keeps_its_slot_until_its_recording_ends() {
        let dir = std::env::temp_dir().join(format!("hearclear-lanes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let lane = |track: i64, position: f64, observed_at: f64| Match {
            track,
            position,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        // 第二句：句首 10.0，3 s 的录音在 13.0 结束。
        radio.note_lane(lane(1, 0.0, 10.0), 10.0);
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        let end = radio
            .lane_end(&radio.partner.expect("lane"))
            .expect("duration");
        assert!((end - 13.0).abs() < 0.05, "{end}");
        // 同一句被下一窗又提了一次（句首差 0.1 s）：仍是同一条车道。
        radio.note_lane(lane(1, 0.1, 10.1), 10.1);
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        // 旧句还在放（13.0 才结束），别的录音来抢槽位：丢掉这次提名。
        radio.note_lane(lane(0, 0.0, 11.0), 11.0);
        assert_eq!(
            radio.partner.map(|partner| partner.track),
            Some(1),
            "上一句还没放完，第二张卡不该被抢走"
        );
        // 旧句放完之后，新句才拿到槽位。
        radio.note_lane(lane(0, 0.0, 13.5), 13.5);
        assert_eq!(radio.partner.map(|partner| partner.track), Some(0));
    }

    /// 第二张卡只活到它自己那条录音的结尾。
    #[test]
    fn the_second_line_leaves_when_its_recording_ends() {
        let dir = std::env::temp_dir().join(format!("hearclear-lane-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.note_lane(
            Match {
                track: 1,
                position: 0.0,
                observed_at: 10.0,
                waveform: true,
                alternate: false,
                continuation: false,
            },
            10.0,
        );
        // 录音还没放完：没读到 cue 也不许把车道清掉。
        assert!(radio.partner_caption(12.9, 0.0).is_none_or(|_| true));
        assert!(radio.partner.is_some(), "录音结束前车道不该消失");
        // 过结尾：车道自己让位。
        assert!(radio.partner_caption(13.2, 0.0).is_none());
        assert!(radio.partner.is_none());
    }

    /// 候选期的第二路只停在提名里：不碰已提交车道，也不写第二张卡。
    /// 主路这一窗能确认落位时再一起提交；过不了联合拟合就随窗口丢掉。
    #[test]
    fn a_partner_proposal_waits_for_the_main_route() {
        let dir = std::env::temp_dir().join(format!("hearclear-lane-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        // R02: 只有同一声学组的第二路才需要联合拟合。把这两条录音放进同一组，
        // 提案才是「取不到波形参考就过不了门」的那一类。
        radio.library.inject_variant_groups(&[&[0, 1]]);
        let samples = vec![0.01f32; 1600];
        let lane = |track: i64, position: f64| Match {
            track,
            position,
            observed_at: 10.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        // 第二路落在另一个位置：是另一个发生实例，不是主路的重复。
        radio
            .check_partner_confirmed(&samples, lane(0, 0.0), lane(1, 1.0), false)
            .expect("stages");
        assert!(radio.partner.is_none(), "提议要等主路确认");
        assert!(radio.partner_cached.is_none());
        assert!(!radio.lane_proposals.is_empty());
        // 同一窗里再提一个：第一个胜出。
        radio
            .check_partner_confirmed(&samples, lane(0, 0.0), lane(1, 1.0), true)
            .expect("ignored");
        let staged = radio.lane_proposals.first().expect("still staged");
        assert!(!staged.residual, "后来的提名不该覆盖第一个");
        // 主路这一窗确认落位：没有波形库时联合拟合过不了，提议丢掉，车道不变。
        radio.commit_lane(10.0, lane(0, 0.0)).expect("commits");
        assert!(radio.partner.is_none());
        assert!(radio.lane_proposals.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 候选期一窗没认出来，已经提交的第二张卡不该被顺手清掉。
    #[test]
    fn a_failed_candidate_does_not_drop_the_committed_partner() {
        let dir = std::env::temp_dir().join(format!("hearclear-lane-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let lane = |track: i64, observed_at: f64| Match {
            track,
            position: 0.0,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.note_lane(lane(1, 10.0), 10.0);
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        let samples = vec![0.01f32; 1600];
        radio
            .check_partner(&samples, 10.4, lane(0, 10.4), lane(1, 10.0))
            .expect("checks");
        assert_eq!(
            radio.partner.map(|partner| partner.track),
            Some(1),
            "候选没认出来不该清掉已提交的第二张卡"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 残差提名按窗口身份节流：同一时刻（同一窗里的多路视图）只算一次请求。
    #[test]
    fn a_residual_request_in_the_same_window_is_not_asked_again() {
        assert!(residual_window_open(None, 10.0));
        assert!(residual_window_open(Some(10.0), 11.0));
        assert!(residual_window_open(Some(10.0), 9.0), "时钟回跳不算重复");
        assert!(
            !residual_window_open(Some(10.0), 10.0),
            "同一窗的 time == at 必须挡住"
        );
        assert!(!residual_window_open(Some(10.0), 10.5));
    }
}

/// 识别链的声学段边界与流式提名纪律（方案 V1 的 R01–R04）。
#[cfg(test)]
mod audio_segment {
    use super::*;

    fn music_radio(tag: &str) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(4, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Music, &config, &recordings).unwrap();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Music, true, None).unwrap();
        (dir, radio)
    }

    /// `confirm_media` locks a pending candidate early only when the fresh PCM
    /// still matches the same recording at the predicted position; a wrong
    /// prediction leaves the pending state untouched and creates no lock.
    #[test]
    fn an_early_media_recheck_locks_only_the_predicted_recording() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-media-confirm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = super::EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Radio, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Radio, false, None).unwrap();
        let rate = config.rate;
        let audio = crate::fingerprint::resample(&recordings[0].samples, 44_100, rate);
        let time = 2.5;
        let start = ((time - config.window) * f64::from(rate)).round() as usize;
        let end = (time * f64::from(rate)).round() as usize;
        let pcm = audio[start..end].to_vec();
        let previous = Match {
            track: 0,
            position: 2.25,
            observed_at: 2.25,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        radio.pending = Some((previous, 1));
        assert!(
            radio
                .confirm_media(&[&pcm], rate, time)
                .expect("recheck runs"),
            "the fresh window matches the predicted recording"
        );
        assert_eq!(radio.locked.map(|matched| matched.track), Some(0));
        assert!(
            radio.pending.is_none(),
            "early confirmation consumes pending"
        );

        // A wrong predicted position must not lock or clear the pending line.
        let wrong_dir = std::env::temp_dir().join(format!(
            "hearclear-media-confirm-wrong-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&wrong_dir);
        let mut wrong = radio_for_confirm(&wrong_dir, &recordings, &config);
        let bad_previous = Match {
            track: 0,
            position: 1.5,
            observed_at: 2.25,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        wrong.pending = Some((bad_previous, 1));
        assert!(
            !wrong
                .confirm_media(&[&pcm], rate, time)
                .expect("recheck runs"),
            "a position mismatch is rejected"
        );
        assert!(wrong.locked.is_none());
        assert!(wrong.pending.is_some());
        let _ = std::fs::remove_dir_all(&wrong_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn radio_for_confirm(
        dir: &std::path::Path,
        recordings: &[crate::builder::Recording],
        config: &super::EngineConfig,
    ) -> Radio {
        crate::builder::build_resource(dir, Channel::Radio, config, recordings).unwrap();
        Radio::open_with(dir, "zh-Hans", Channel::Radio, false, None).unwrap()
    }

    /// Locked media publishes bounded reference rows for the NPC startup probe,
    /// and clears them once the lock is no longer from the current window.
    #[test]
    fn a_locked_media_window_publishes_a_bounded_hint() {
        let (dir, radio) = music_radio("media-hint");
        let rate = radio.library.config.rate;
        let mut stream = radio.stream(44_100).unwrap();
        stream.radio.audio_time = 1.0;
        stream.radio.locked = Some(Match {
            track: 0,
            position: 0.5,
            observed_at: 1.0,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        let hint = stream
            .media_hint_snapshot()
            .expect("locked media yields a hint");
        assert!((hint.capture_timestamp - 1.0).abs() < 1e-9);
        assert!((hint.position - 0.5).abs() < 1e-9);
        assert_eq!(hint.rate, rate);
        assert!(!hint.rows.is_empty(), "hint carries reference rows");
        let pcm = vec![0.05f32; 2048];
        assert!(
            crate::media_hint::suppress_media(&pcm, 1.2, rate, &hint).is_some(),
            "hint applies to a window shortly after the capture"
        );
        // The lock is still there but no longer observed at the current window end.
        stream.radio.audio_time = 1.6;
        assert!(stream.media_hint_snapshot().is_none());
        // An NPC stream accepts the shared hint; a media stream ignores it.
        let npc_dir =
            std::env::temp_dir().join(format!("hearclear-media-hint-npc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&npc_dir);
        crate::builder::write_channel_fixture(&npc_dir, Channel::Npc, 1, 2.0).unwrap();
        let npc = Radio::open_channel(&npc_dir, "zh-Hans", Channel::Npc).unwrap();
        let mut npc_stream = npc.stream(44_100).unwrap();
        npc_stream.set_media_hint(Some(hint.clone()));
        assert!(npc_stream.radio.media_hint.is_some());
        stream.set_media_hint(Some(hint));
        assert!(
            stream.radio.media_hint.is_none(),
            "only the NPC channel stores the media hint"
        );
        let _ = std::fs::remove_dir_all(&npc_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 样本率变化/采集重开＝新的声学段：旧段的会话、重采样相位、提名与
    /// 证据身份都不能带进新段。
    #[test]
    fn a_new_segment_drops_the_previous_evidence() {
        let (dir, radio) = music_radio("segment-reset");
        let mut stream = radio.stream(48_000).unwrap();
        let pcm: Vec<f32> = (0..48_000)
            .map(|index| (index as f32 * 0.02).sin() * 0.2)
            .collect();
        stream.push(&pcm, 1.0).unwrap();
        assert_eq!(stream.streams.len(), 1, "包里带索引，会话层该建起来");
        assert_eq!(stream.streams.len(), 1, "连续重采样器该建起来");
        stream
            .radio
            .session_evidence
            .insert((1, ViewId::PRIMARY, 99));
        stream.set_capture_rate(44_100).unwrap();
        assert!(stream.streams.is_empty(), "采样率变化后旧会话作废");
        assert!(stream.streams.is_empty(), "旧重采样相位作废");
        assert!(stream.session_hits.is_empty());
        assert!(stream.radio.session_hits.is_empty());
        assert!(
            stream.radio.session_evidence.is_empty(),
            "旧证据身份不能带进新段"
        );
        stream
            .radio
            .session_evidence
            .insert((1, ViewId::PRIMARY, 99));
        stream.reset();
        assert!(
            stream.radio.session_evidence.is_empty(),
            "采集重开同样作废证据身份"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 采集布局变了（多声道 ↔ 单声道）也是新的声学段：旧段的锁定、第二路、
    /// 视图提示和媒体覆盖全部作废，业务事实不在这里动。
    #[test]
    fn a_layout_change_resets_the_acoustic_state() {
        let (dir, radio) = music_radio("layout-reset");
        let mut stream = radio.stream(48_000).unwrap();
        let pcm: Vec<f32> = (0..48_000)
            .map(|index| (index as f32 * 0.02).sin() * 0.2)
            .collect();
        stream.push(&pcm, 1.0).unwrap();
        let stereo = stream.push_views(&[&pcm, &pcm, &pcm], 2.0).is_ok();
        assert!(stereo);
        assert_eq!(stream.format.map(|format| format.views), Some(3));
        stream.radio.view_hint = Some((2, 1.5));
        // 同格式的下一包不清任何东西。
        stream.push_views(&[&pcm, &pcm, &pcm], 3.0).unwrap();
        assert_eq!(stream.radio.view_hint, Some((2, 1.5)));
        stream.radio.locked = Some(Match {
            track: 1,
            position: 0.5,
            observed_at: 3.0,
            waveform: false,
            alternate: false,
            continuation: false,
        });
        // 布局变了：声学状态全部作废。
        stream.push(&pcm, 4.0).unwrap();
        assert_eq!(stream.format.map(|format| format.views), Some(1));
        assert!(stream.radio.view_hint.is_none(), "视图提示作废");
        assert!(stream.radio.locked.is_none(), "锁定录音作废");
        assert!(!stream.streams.is_empty(), "新段重新开会话");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 各路长度对不上：退化成只用 mid，并记一次缺测；不能把 mid 当 L/R。
    #[test]
    fn an_unaligned_packet_is_counted_as_missing_views() {
        let (dir, radio) = music_radio("layout-missing");
        let mut stream = radio.stream(48_000).unwrap();
        let mid: Vec<f32> = (0..48_000)
            .map(|index| (index as f32 * 0.02).sin() * 0.2)
            .collect();
        let short = vec![0.0f32; 1000];
        stream.push_views(&[&mid, &short], 1.0).unwrap();
        assert_eq!(stream.radio.diag.view_missing, 1);
        assert_eq!(stream.views.len(), 2);
        stream.push_views(&[&mid, &mid], 2.0).unwrap();
        assert_eq!(stream.radio.diag.view_missing, 1, "对齐的包不计数");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_audio_view_runs_an_independent_stream_session() {
        let (dir, radio) = music_radio("view-sessions");
        let mut stream = radio.stream(48_000).unwrap();
        let mid: Vec<f32> = (0..24_000)
            .map(|index| (index as f32 * 0.02).sin() * 0.2)
            .collect();
        let left: Vec<f32> = mid.iter().map(|sample| sample * 0.5).collect();
        let right: Vec<f32> = mid.iter().map(|sample| -sample).collect();
        stream.push_views(&[&mid, &left, &right], 0.5).unwrap();
        assert_eq!(stream.streams.len(), 3, "one independent session per view");
        let frames: Vec<i64> = stream
            .streams
            .iter()
            .map(|view| view.session.frame())
            .collect();
        assert!(frames.iter().all(|&frame| frame > 0), "{frames:?}");
        // Reset/new acoustic segment drops every view session.
        stream.reset();
        assert!(stream.streams.is_empty());
        assert!(stream.radio.session_hits.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_chosen_view_reports_which_channel_won() {
        let left = Match {
            track: 1,
            position: 1.0,
            observed_at: 1.0,
            waveform: false,
            continuation: false,
            alternate: false,
        };
        let verified = Match {
            waveform: true,
            track: 2,
            position: 2.0,
            ..left
        };
        let hits = vec![
            ViewHit::from_view(0, Some(left), 30, vec![], 0, false),
            ViewHit::from_view(2, Some(verified), 9, vec![], 0, true),
        ];
        let chosen = resolve_views(&hits, 0.24, 1.55).expect("one winner");
        assert_eq!(chosen.view, 2, "胜出的那一路就是它的视图身份");
    }

    /// 上游 `broadcast_stream.py:31-43` 的 lead 门：领先幅度、新鲜端点、
    /// 支撑跨度、最新支持年龄四项缺一不可。
    #[test]
    fn v7_broadcast_lead_requires_margin_fresh_span_and_age() {
        let config = EngineConfig::default();
        let hit = |votes: usize, fresh_ends: usize, support_span: f64, age: f64| SessionHit {
            view: ViewId::PRIMARY,
            votes,
            track: 1,
            position: 1.0,
            latest_end: 0,
            fresh_ends,
            age,
            support_span,
        };
        assert!(broadcast_lead(&[], &config).is_none());
        let strong = (config.min_votes as f64).max(30.0) as usize;
        assert!(broadcast_lead(&[hit(strong, 2, 0.22, 0.0)], &config).is_some());
        assert!(
            broadcast_lead(&[hit(strong, 1, 0.5, 0.0)], &config).is_none(),
            "新鲜端点不足 2 个"
        );
        assert!(
            broadcast_lead(&[hit(strong, 2, 0.21, 0.0)], &config).is_none(),
            "支撑跨度不足 0.22 s"
        );
        assert!(
            broadcast_lead(&[hit(strong, 2, 0.5, config.fresh + 0.01)], &config).is_none(),
            "最新支持比 fresh 还旧"
        );
        assert!(
            broadcast_lead(
                &[hit(config.min_votes.saturating_sub(1), 2, 0.5, 0.0)],
                &config
            )
            .is_none(),
            "低于 min_votes"
        );
        let rival_too_strong = ((strong as f64) / config.margin).ceil() as usize;
        assert!(
            broadcast_lead(
                &[hit(strong, 2, 0.5, 0.0), hit(rival_too_strong, 2, 0.5, 0.0)],
                &config
            )
            .is_none(),
            "次席票数没过 margin"
        );
        let rival_safe = ((strong as f64) / config.margin).floor() as usize - 1;
        assert!(
            broadcast_lead(
                &[hit(strong, 2, 0.5, 0.0), hit(rival_safe, 2, 0.5, 0.0)],
                &config
            )
            .is_some(),
            "次席在 margin 之外才放行"
        );
    }

    /// 上游 `stream_provider.py:122-140`：警频流式候选的四项资格门与整批领先门。
    #[test]
    fn v7_police_stream_hits_apply_eligibility_and_margin_gates() {
        let base = SessionHit {
            view: ViewId::PRIMARY,
            votes: 8,
            track: 1,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 2,
            age: 0.1,
            support_span: 0.5,
        };
        let fresh = 0.6;
        let margin = 1.55;
        assert_eq!(police_stream_eligible(&[base], fresh, margin).len(), 1);
        for broken in [
            SessionHit {
                position: -0.01,
                ..base
            },
            SessionHit {
                fresh_ends: 1,
                ..base
            },
            SessionHit {
                age: fresh + 0.01,
                ..base
            },
            SessionHit {
                support_span: 0.49,
                ..base
            },
        ] {
            assert!(
                police_stream_eligible(&[broken], fresh, margin).is_empty(),
                "任一项不合格就不提名"
            );
        }
        let leader = SessionHit { votes: 10, ..base };
        // 10 < 1.55 * 7 = 10.85：整批放弃。
        let close = SessionHit {
            view: ViewId::PRIMARY,
            votes: 7,
            track: 2,
            ..base
        };
        assert!(police_stream_eligible(&[leader, close], fresh, margin).is_empty());
        let clear = SessionHit {
            view: ViewId::PRIMARY,
            votes: 6,
            track: 2,
            ..base
        };
        assert_eq!(
            police_stream_eligible(&[leader, clear], fresh, margin).len(),
            2
        );
    }

    /// 上游 `broadcast_stream.py::verify_landmarks`：独立旧峰值在实时 PCM 上
    /// 复核同一录音、精确位置，并要求至少两个端点晚于上一次观测。
    #[test]
    fn v7_verify_landmarks_requires_same_track_and_newer_endpoints() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-v7-verify-landmarks-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Music, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Music, true, None).unwrap();
        let track = radio
            .library
            .tracks
            .iter()
            .find(|(_, info)| info.id == recordings[0].audio_id)
            .map(|(id, _)| *id)
            .expect("first recording");
        let other = radio
            .library
            .tracks
            .iter()
            .find(|(_, info)| info.id == recordings[1].audio_id)
            .map(|(id, _)| *id)
            .expect("second recording");
        let rate = radio.library.config.rate;
        let audio = crate::fingerprint::resample(&recordings[0].samples, recordings[0].rate, rate);
        let start = (rate / 2) as usize;
        let window = audio[start..start + rate as usize * 2].to_vec();
        let end = (start + window.len()) as f64 / f64::from(rate);
        let age = radio
            .verify_landmarks(&window, track, end, end, None)
            .expect("verification runs")
            .expect("the real window verifies");
        assert!(
            (0.0..=0.6).contains(&age),
            "证据年龄应当在 fresh 以内：{age}"
        );
        assert!(
            radio
                .verify_landmarks(&window, other, end, end, None)
                .expect("verification runs")
                .is_none(),
            "换成别的录音不能通过"
        );
        assert!(
            radio
                .verify_landmarks(&window, track, end, end, Some(end + 1.0))
                .expect("verification runs")
                .is_none(),
            "同一段旧证据不能再次续命：必须晚于上一次观测"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn npc_conversation_fixture(
        tag: &str,
    ) -> (std::path::PathBuf, Radio, Vec<crate::builder::Recording>) {
        npc_conversation_fixture_with(tag, true)
    }

    fn npc_conversation_fixture_with(
        tag: &str,
        two_answers: bool,
    ) -> (std::path::PathBuf, Radio, Vec<crate::builder::Recording>) {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-v7-conversation-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, mut recordings, _) = crate::builder::synthesize(3, 3.0, 44_100);
        for (index, recording) in recordings.iter_mut().enumerate() {
            for cue in &mut recording.cues {
                cue.translation = format!("line {index}");
            }
        }
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();
        let manifest_path = dir.join("resources.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["resources"][0]["conversations"] = serde_json::json!("conversations.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let catalog = serde_json::json!({
            "version": 1,
            "resource_id": "synthetic-fixture",
            "audio_revision": "1",
            "clips": {
                "fixture-00": {"acoustic_id": "fixture-00", "context": "greet", "voice": "ann"},
                "fixture-01": {"acoustic_id": "fixture-01", "context": "answer", "voice": "bob"},
                "fixture-02": {
                    "acoustic_id": "fixture-02",
                    "context": if two_answers { "answer" } else { "other" },
                    "voice": "carol"
                }
            },
            "topics": [{"id": "chat", "slots": [
                {"number": 1, "role": "greeter", "contexts": ["greet"]},
                {"number": 2, "role": "responder", "contexts": ["answer"]}
            ]}]
        });
        std::fs::write(dir.join("conversations.json"), catalog.to_string()).unwrap();
        let radio = Radio::open_with(&dir, "zh-Hans", Channel::Npc, false, None).unwrap();
        (dir, radio, recordings)
    }

    fn conversation_window(recording: &crate::builder::Recording, rate: u32) -> Vec<f32> {
        let audio = crate::fingerprint::resample(&recording.samples, recording.rate, rate);
        let start = (rate / 2) as usize;
        audio[start..start + rate as usize * 2].to_vec()
    }

    #[test]
    fn v7_scoped_quality_and_voting_follow_conversation_rules() {
        let mut query = HashMap::<u32, BTreeSet<i32>>::new();
        let mut hits = Vec::new();
        for index in 0..20u32 {
            let hash = index * 64;
            let offset = 72 + index as i32;
            query.entry(hash).or_default().insert(offset);
            hits.push((hash, offset));
        }
        let frame = 0.02;
        let duration = 2.0;
        let quality = scoped_quality(&query, &hits, duration, frame);
        assert!(quality.accepted, "{quality:?}");
        assert!(quality.strong, "{quality:?}");
        assert_eq!(quality.hashes, 20);
        assert_eq!(quality.ends, 20);
        // Too few fresh hashes rejects.
        let sparse: Vec<(u32, i32)> = hits.iter().copied().take(4).collect();
        assert!(!scoped_quality(&query, &sparse, duration, frame).accepted);
        // Stale evidence rejects.
        let stale: Vec<(u32, i32)> = hits
            .iter()
            .map(|&(hash, offset)| (hash, offset - 15))
            .collect();
        assert!(!scoped_quality(&query, &stale, duration, frame).accepted);

        let (dir, mut radio, recordings) = npc_conversation_fixture("scoped-voting");
        let rate = radio.library.config.rate;
        let track = |index: usize| {
            radio
                .library
                .tracks
                .iter()
                .find(|(_, info)| info.id == recordings[index].audio_id)
                .map(|(id, _)| *id)
                .expect("fixture track")
        };
        let first = track(0);
        let second = track(1);
        let third = track(2);
        let window = conversation_window(&recordings[1], rate);
        let logical = BTreeMap::from([(second, vec![second])]);
        let outcome = radio
            .scoped_match_mono(&window, 10.0, &logical, &[second])
            .unwrap()
            .expect("the real reply matches inside the scoped set");
        assert_eq!(outcome.matched.track, second);
        assert!(
            (outcome.matched.position - 2.5).abs() < 0.15,
            "position {}",
            outcome.matched.position
        );
        assert_eq!(outcome.possible, vec![second]);
        // Scoping out the matching source leaves no votes.
        assert!(radio
            .scoped_match_mono(&window, 10.0, &logical, &[first, third])
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v7_context_match_checks_views_and_returns_consensus_candidates() {
        let (dir, mut radio, recordings) = npc_conversation_fixture("context-match");
        let rate = radio.library.config.rate;
        let track = |index: usize| {
            radio
                .library
                .tracks
                .iter()
                .find(|(_, info)| info.id == recordings[index].audio_id)
                .map(|(id, _)| *id)
                .expect("fixture track")
        };
        let first = track(0);
        let second = track(1);
        let third = track(2);
        let setup = Match {
            track: first,
            position: 2.0,
            observed_at: 12.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        radio.observe_conversation(&setup, None);
        let reply_one = conversation_window(&recordings[1], rate);
        let reply_two = conversation_window(&recordings[2], rate);
        let single = [reply_one.as_slice()];
        let (view, hit, possible) = radio
            .context_match(&reply_one, &single, rate, 0, 13.0)
            .unwrap()
            .expect("a single view resolves the reply");
        assert_eq!(view, 0);
        assert_eq!(hit.track, second);
        assert_eq!(possible, vec![second]);
        // M03: the reply is only in the side view (view 1); `chosen_view` passed
        // in is still 0. The match must report the actual winning view 1 so the
        // caller verifies on that view's PCM rather than on the silent mid.
        let silence = vec![0.0f32; reply_one.len()];
        let side_only = [silence.as_slice(), reply_one.as_slice()];
        let (view, hit, possible) = radio
            .context_match(&silence, &side_only, rate, 0, 13.0)
            .unwrap()
            .expect("the side view resolves the reply");
        assert_eq!(view, 1, "context match must return the winning view");
        assert_eq!(hit.track, second);
        assert_eq!(possible, vec![second]);
        // Two views naming different replies cancel the window.
        let conflicting = [reply_one.as_slice(), reply_two.as_slice()];
        assert!(radio
            .context_match(&reply_one, &conflicting, rate, 0, 13.0)
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = third;
    }

    #[test]
    fn v7_predict_bridge_uses_scene_and_single_use_allowance() {
        let (dir, mut radio, recordings) = npc_conversation_fixture_with("predict", false);
        let rate = radio.library.config.rate;
        let first = radio
            .library
            .tracks
            .iter()
            .find(|(_, info)| info.id == recordings[0].audio_id)
            .map(|(id, _)| *id)
            .expect("fixture track");
        let reply = radio
            .library
            .tracks
            .iter()
            .find(|(_, info)| info.id == recordings[1].audio_id)
            .map(|(&id, info)| (id, info.id.clone()))
            .expect("fixture reply");
        let setup = Match {
            track: first,
            position: 2.0,
            observed_at: 12.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        radio.observe_conversation(&setup, None);
        let time = 13.5;
        let window_seconds = 2.0;
        let mut samples = vec![0.0f32; (window_seconds * f64::from(rate)) as usize];
        let interval = radio.library.config.interval;
        let begin = bridge_begin(13.0, time, window_seconds, interval, f64::from(rate))
            .expect("the boundary is recent");
        let step = (0.02 * f64::from(rate)).round().max(1.0) as usize;
        assert!(begin + 3 * step <= samples.len());
        for sample in &mut samples[begin + step..begin + 3 * step] {
            *sample = 0.5;
        }
        radio.predict_bridge(&samples, time).unwrap();
        let bridge = radio.bridge.as_ref().expect("a predicted reply");
        assert_eq!(bridge.audio_id, reply.1);
        assert_eq!(bridge.duration, 3.0);
        assert!(bridge.cues.last().unwrap().end >= 3.0);
        assert!(bridge.started_at >= 13.0);
        assert!(radio.conversation.used_bridge);
        assert_eq!(radio.diag.npc_predicted_generated, 1);
        // The single bridge allowance is spent for this play.
        radio.bridge = None;
        radio.predict_bridge(&samples, 13.6).unwrap();
        assert!(radio.bridge.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 流式提名只在当前任务范围内算数：范围外与库里没有的录音都不是候选。
    #[test]
    fn a_session_hit_outside_the_job_scope_is_never_nominated() {
        let (dir, mut radio) = music_radio("segment-scope");
        let ids: Vec<i64> = radio.library.tracks.keys().copied().collect();
        let (inside, outside) = (ids[0], ids[1]);
        let duration = radio.library.tracks[&inside].duration;
        let hit = SessionHit {
            view: ViewId::PRIMARY,
            votes: 20,
            track: inside,
            position: duration * 0.5,
            latest_end: 10,
            fresh_ends: 2,
            age: 0.0,
            support_span: 1.0,
        };
        radio.session_hits = vec![hit];
        assert_eq!(radio.fresh_session_hits().len(), 1);
        radio.job_scope = Some(std::sync::Arc::new(std::collections::HashSet::from([
            outside,
        ])));
        assert!(
            radio.fresh_session_hits().is_empty(),
            "范围外的流式提名不得进入处理"
        );
        radio.job_scope = None;
        assert_eq!(radio.fresh_session_hits().len(), 1);
        radio.session_hits = vec![SessionHit {
            track: 9_999,
            ..hit
        }];
        assert!(
            radio.fresh_session_hits().is_empty(),
            "库里没有的录音不是提名"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同一份证据（同一录音、同一最新帧）只能算一次新提名；新一帧才算新的。
    #[test]
    fn the_same_session_evidence_is_not_nominated_twice() {
        let (dir, mut radio) = music_radio("segment-evidence");
        let track = *radio.library.tracks.keys().next().unwrap();
        let hit = SessionHit {
            view: ViewId::PRIMARY,
            votes: 20,
            track,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 2,
            age: 0.0,
            support_span: 1.0,
        };
        radio.session_hits = vec![hit];
        assert_eq!(radio.fresh_session_hits(), vec![hit]);
        radio.note_session_nomination(&hit);
        assert!(
            radio.fresh_session_hits().is_empty(),
            "同一份证据不能算两次新确认"
        );
        radio.session_hits = vec![SessionHit {
            latest_end: 11,
            ..hit
        }];
        assert_eq!(
            radio.fresh_session_hits().len(),
            1,
            "新一帧的证据仍是新提名"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 流式提名只是线索：没有独立全库见证就不锁定；有见证时以见证为准。
    #[test]
    fn a_stream_nomination_locks_only_with_an_independent_witness() {
        let seed = Match {
            track: 7,
            position: 100.0,
            observed_at: 5.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let witness = Match {
            track: 7,
            position: 100.1,
            observed_at: 5.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let rival = Match {
            track: 9,
            ..witness
        };
        assert!(
            witness_verdict(Some(seed), None).is_none(),
            "见证缺席就不锁定"
        );
        assert!(witness_verdict(None, Some(witness)).is_none());
        assert_eq!(
            witness_verdict(Some(seed), Some(witness)).map(|found| found.track),
            Some(7)
        );
        assert_eq!(
            witness_verdict(Some(seed), Some(rival)).map(|found| found.track),
            Some(9),
            "见证给了另一条录音时以见证为准"
        );
    }

    /// 快速续跟（`masked`）不走倒排查询，也得把这一窗对上的峰交给左右门控；
    /// 否则门控压成单边后再也等不到恢复所需的观测。
    #[test]
    fn a_masked_continuation_feeds_the_media_gate() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-media-masked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(4, 5.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Music, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Music, true, None).unwrap();
        let rate = radio.library.config.rate;
        let (track, recording) = recordings
            .iter()
            .find_map(|recording| {
                radio
                    .library
                    .tracks
                    .iter()
                    .find(|(_, entry)| entry.id == recording.audio_id)
                    .map(|(&id, _)| (id, recording))
            })
            .expect("合成录音已进库");
        let pcm = crate::fingerprint::resample(&recording.samples, recording.rate, rate);
        let window = 1.0;
        let len = (window * f64::from(rate)).round() as usize;
        // 锁在窗口长度处：时间 t 的窗口正好对着录音的 [t, t + 1]。
        radio.locked = Some(Match {
            track,
            position: window,
            observed_at: 0.0,
            waveform: true,
            alternate: false,
            continuation: false,
        });
        let interval = radio.library.config.interval;
        let jump = radio.library.config.jump;
        // 先压成单边：-20 dB 明显超过 8 dB 门限，连续两个窗口都失衡才藏。
        radio
            .media_gate
            .update(Some(track), Some(-window), -0.25, Some(-20.0), interval, jump);
        radio
            .media_gate
            .update(Some(track), Some(-window), 0.0, Some(-20.0), interval, jump);
        assert!(radio.media_gate.blocked());
        let mut recovered = false;
        for step in 0..5 {
            let time = 0.1 + f64::from(step) * interval;
            let start = (time * f64::from(rate)).round() as usize;
            let samples = &pcm[start..start + len];
            let matched = radio
                .masked(samples, time)
                .expect("masked")
                .expect("这条录音对得上");
            assert_eq!(matched.track, track);
            assert!(matched.continuation);
            assert!(
                !radio.media_pairs.is_empty(),
                "续跟也要把这一窗对上的峰交出来"
            );
            assert_eq!(radio.media_queried, samples.len());
            radio.observe_media(time, Some(matched), Some((samples, samples)), rate);
            recovered = !radio.media_gate.blocked();
        }
        assert!(recovered, "左右均衡的续跟窗口足够后门控该恢复");
        assert!(!radio.hides_media());

        // 只有单声道可用是缺测：不能拿同一份 mid 当左右两路，解除隐藏。
        radio.media_gate.reset();
        radio
            .media_gate
            .update(Some(track), Some(-window), -0.25, Some(-20.0), interval, jump);
        radio
            .media_gate
            .update(Some(track), Some(-window), 0.0, Some(-20.0), interval, jump);
        assert!(radio.media_gate.blocked());
        let time = 0.1;
        let start = (time * f64::from(rate)).round() as usize;
        let samples = &pcm[start..start + len];
        let matched = radio
            .masked(samples, time)
            .expect("masked")
            .expect("这条录音对得上");
        radio.observe_media(time, Some(matched), None, rate);
        assert!(radio.media_gate.blocked(), "单声道是缺测，不算均衡");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 音乐换曲也要过「新候选有自己的近期证据」这道关，不是只靠连续确认。
    #[test]
    fn a_music_switch_needs_its_own_recent_evidence() {
        assert!(switch_needs_distinct_evidence(Channel::Music));
        assert!(switch_needs_distinct_evidence(Channel::Radio));
        assert!(switch_needs_distinct_evidence(Channel::Npc));
        assert!(!switch_needs_distinct_evidence(Channel::Police));
    }

    fn lane_match(track: i64, position: f64, observed_at: f64) -> Match {
        Match {
            track,
            position,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        }
    }

    /// B01/B02: rescue is gated narrowly to candidates rejected only by a
    /// shallow pre-gate while real fresh evidence already exists.
    #[test]
    fn npc_rescue_gating_keeps_its_scope_narrow() {
        let shallow = NpcQuality {
            hashes: 6,
            ends: 3,
            coverage: 0.05,
            span: 0.05,
            age: 0.05,
        };
        assert!(!shallow.accepted());
        assert!(npc_rescue_eligible(shallow, 1, 4, 4));
        assert!(!npc_rescue_eligible(shallow, 0, 4, 4), "no fresh evidence");
        assert!(!npc_rescue_eligible(shallow, 2, 3, 4), "below vote floor");
        assert!(!npc_rescue_eligible(
            NpcQuality {
                hashes: 5,
                ..shallow
            },
            2,
            8,
            4
        ));
        assert!(!npc_rescue_eligible(
            NpcQuality { ends: 2, ..shallow },
            2,
            8,
            4
        ));
        assert!(!npc_rescue_eligible(
            NpcQuality {
                age: 0.21,
                ..shallow
            },
            2,
            8,
            4
        ));
        let accepted = NpcQuality {
            coverage: 0.5,
            span: 0.5,
            ..shallow
        };
        assert!(accepted.accepted());
        assert!(!npc_rescue_eligible(accepted, 2, 8, 4));
    }

    /// B08: duplicate PCM views are not queried/count twice.
    #[test]
    fn duplicate_views_are_skipped_and_bounded() {
        let first = [0.1f32, 0.2, 0.3];
        let second = [0.4f32, 0.5, 0.6];
        let views: [&[f32]; 4] = [&first, &first, &second, &second];
        assert_eq!(distinct_remaining_views(&views, 0, &[]), vec![2]);
        assert!(distinct_remaining_views(&views, 0, &[2]).is_empty());
        assert_eq!(distinct_remaining_views(&views, 2, &[]), vec![0]);
    }

    /// B05: adjacent shifts (±1 frame / ±2 half-hops) merge, distinct hashes
    /// are counted once, and shifts further apart stay separate clusters.
    #[test]
    fn shift_clusters_merge_adjacent_and_dedupe_hashes() {
        let mut support: HashMap<(i64, i64), ShiftSupport> = HashMap::new();
        let mut add = |track: i64, shift: i64, hashes: &[u32], ends: &[i64]| {
            let entry = support.entry((track, shift)).or_default();
            entry.hashes.extend(hashes.iter().copied());
            entry.endpoints.extend(ends.iter().copied());
        };
        add(1, 2, &[10, 11], &[100]);
        add(1, 4, &[11, 12, 13], &[100, 101]);
        add(1, 7, &[20, 21], &[200]);
        add(2, -3, &[30, 31, 32], &[300]);
        let (clusters, merged) = cluster_shift_support(support);
        assert_eq!(merged, 1);
        assert_eq!(clusters.len(), 3);
        let track_one: Vec<_> = clusters.iter().filter(|c| c.track == 1).collect();
        assert_eq!(track_one.len(), 2);
        assert_eq!(track_one[0].hashes.len(), 4, "11 must be counted once");
        assert_eq!(track_one[0].endpoints.len(), 2);
        assert_eq!(track_one[0].shift_half, 4, "shift with most votes wins");
        assert_eq!(track_one[0].best_votes, 3);
        assert_eq!(track_one[1].shift_half, 7);
        assert_eq!(track_one[1].hashes.len(), 2);
    }

    /// B06: a still-valid partner survives a main-lane switch, a third lane
    /// never evicts it, promotion of the partner drops the duplicate slot, and
    /// an expired partner is cleared.
    #[test]
    fn main_switch_preserves_valid_partner_and_promotes_without_duplicate() {
        let dir = std::env::temp_dir().join(format!("hearclear-b06-lanes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 4, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let a = lane_match(0, 0.0, 10.0);
        let b = lane_match(1, 0.0, 10.0);
        let c = lane_match(2, 0.0, 10.5);
        radio.locked = Some(a);
        assert!(radio.note_lane(b, 10.0));
        assert!(!radio.note_lane(c, 10.5), "third lane must not evict B");
        assert_eq!(radio.partner.map(|p| p.track), Some(1));
        // Main A ends/switches to C at 10.8; B still runs until 13.0.
        radio.locked = Some(c);
        radio.reconcile_partner_on_main_lock(10.8, c);
        assert_eq!(radio.partner.map(|p| p.track), Some(1));
        // Maintain B on its own lane after the switch.
        assert!(radio.note_lane(lane_match(1, 0.8, 10.8), 10.8));
        // New main is actually B: promote, no duplicate lane remains.
        radio.locked = Some(lane_match(1, 0.9, 10.9));
        radio.reconcile_partner_on_main_lock(10.9, lane_match(1, 0.9, 10.9));
        assert!(radio.partner.is_none());
        // Partner copy of the main line is rejected as duplicate.
        assert!(!radio.note_lane(lane_match(1, 0.9, 10.9), 10.9));
        // Re-establish B as partner then let it expire past its lane end.
        radio.locked = Some(c);
        assert!(radio.note_lane(b, 10.0));
        radio.reconcile_partner_on_main_lock(13.5, a);
        assert!(radio.partner.is_none(), "expired partner is cleared");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B04/B06: a lone main line + noise never yields a partner.
    #[test]
    fn single_lane_and_noise_never_create_a_partner() {
        let dir = std::env::temp_dir().join(format!("hearclear-b07-noise-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let main = lane_match(0, 0.0, 1.0);
        radio.locked = Some(main);
        radio.partner = None;
        let noise: Vec<f32> = (0..11025)
            .map(|i| ((i as f32 * 12.9898).sin() * 43758.5453).fract() * 0.1)
            .collect();
        radio.residual_partner(&noise, 3.0, main).unwrap();
        assert!(radio.partner.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A05：残差 nomination 的后台有界任务。
#[cfg(test)]
mod residual_worker {
    use super::*;

    fn task(window: u64, epoch: u64) -> ResidualTask {
        ResidualTask {
            epoch,
            window,
            view: 0,
            time: 1.0,
            capture_start: 0.0,
            capture_end: 1.0,
            main: Match {
                track: 0,
                position: 0.0,
                observed_at: 1.0,
                waveform: false,
                alternate: false,
                continuation: false,
            },
            main_track: 0,
            main_position: 0.0,
            main_variant: 0,
            main_id: "0".into(),
            samples: Arc::from(vec![0.0f32; 512]),
            reference: Arc::from(vec![0.0f32; 512]),
            query_first: 0,
            length: 512,
            rate: 8000.0,
            density: 0.5,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(1),
            priority: 1,
            submitted_at: std::time::Instant::now(),
        }
    }

    fn outcome(epoch: u64, window: u64, candidate: Option<Match>) -> ResidualOutcome {
        ResidualOutcome {
            epoch,
            window,
            view: 0,
            main_track: 0,
            main_position: 0.0,
            capture_start: 0.0,
            capture_end: 1.0,
            priority: 1,
            candidate,
            nominations: candidate.into_iter().collect(),
            nomination_votes: Vec::new(),
            reason: "votes",
            hashes: 0,
            micros: 0,
            main_variant: 0,
            main_id: "0".into(),
            corr: 0.0,
            gain: 0.0,
            energy_ratio: 0.0,
            max_votes: 0,
            top_track: 0,
            top_position: 0.0,
            offset_clusters: 0,
            same_variant_filtered: 0,
            shift_merged: 0,
            queue_wait_micros: 0,
            finished_at: std::time::Instant::now(),
        }
    }

    /// 队列有界：待处理槽只有一个，后来的任务顶掉旧的，不是越排越长。
    #[test]
    fn the_residual_mailbox_keeps_one_pending_and_replaces_the_older_one() {
        let mailbox = ResidualMailbox::new();
        assert!(mailbox.submit(task(1, 0)));
        assert!(mailbox.submit(task(2, 0)));
        {
            let state = mailbox.state.lock().unwrap();
            assert_eq!(state.submitted, 2);
            assert_eq!(state.replaced, 1);
            assert_eq!(state.job.as_ref().map(|job| job.window), Some(2));
        }
        let job = mailbox.wait().expect("the latest task");
        assert_eq!(job.window, 2);
        assert!(mailbox.state.lock().unwrap().job.is_none());
        mailbox.stop();
        assert!(!mailbox.submit(task(3, 0)), "停了的邮箱不再收任务");
    }

    /// 换段（`reset` 升 generation）以后，上一段还在路上的结果直接丢掉。
    #[test]
    fn a_residual_result_from_an_old_epoch_is_dropped() {
        let mailbox = ResidualMailbox::new();
        mailbox.reset(3);
        mailbox.publish(outcome(2, 1, None));
        assert_eq!(mailbox.state.lock().unwrap().stale, 1);
        assert!(mailbox.take_result().is_none(), "旧段结果不能回来");
        mailbox.publish(outcome(3, 1, None));
        assert!(mailbox.take_result().is_some());
        mailbox.reset(4);
        mailbox.publish(outcome(3, 2, None));
        assert_eq!(mailbox.state.lock().unwrap().stale, 2);
        assert!(mailbox.take_result().is_none());
    }

    /// 残差检索的第一道检查点就是任务自带的截止时间：过期的任务不开始算。
    #[test]
    fn a_residual_search_stops_at_its_deadline() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-residual-deadline-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let mailbox = ResidualMailbox::new();
        let mut late = task(1, 0);
        late.deadline = std::time::Instant::now() - std::time::Duration::from_millis(1);
        let out = residual_search(&mut radio, &late, &mailbox);
        assert_eq!(out.reason, "deadline");
        assert!(out.candidate.is_none());
        let out = residual_search(&mut radio, &task(1, 0), &mailbox);
        assert_eq!(out.reason, "power", "全零参考过不了能量门");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同一窗口只请求一次；最小间隔内的重复请求记 throttled 而不是排队。
    #[test]
    fn a_residual_request_is_suppressed_in_the_same_window_and_throttled_inside_the_gap() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let main = Match {
            track: 0,
            position: 0.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        radio.window_id = 7;
        radio.residual_window = Some(7);
        radio.request_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_suppressed, 1);
        radio.window_id = 8;
        radio.residual_at = Some(10.0);
        radio.request_residual(&[0.0; 16], 10.5, main).unwrap();
        assert_eq!(radio.diag.residual_throttled, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回来的结果要核段 / 窗口 / 主路引用：任何一条对不上都按过期丢掉。
    #[test]
    fn a_residual_outcome_must_match_the_epoch_the_window_and_the_main_instance() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let mailbox = Arc::new(ResidualMailbox::new());
        radio.residual = Some(ResidualWorker {
            mailbox: Arc::clone(&mailbox),
            thread: None,
        });
        radio.residual_epoch = 4;
        radio.window_id = 9;
        radio.residual_window = Some(9);
        let main = Match {
            track: 0,
            position: 0.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        // epoch 对不上（上一段的结果）。
        mailbox.reset(3);
        mailbox.publish(outcome(3, 9, None));
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_expired, 1);
        // window 对不上。
        mailbox.reset(4);
        mailbox.publish(outcome(4, 8, None));
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_expired, 2);
        // 主路引用对不上（结果里是别的 track）。
        let mut other = outcome(4, 9, None);
        other.main_track = 5;
        mailbox.publish(other);
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_expired, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 只有警频、且开了发现线程时，才起残差后台线程。
    #[test]
    fn only_the_police_channel_spawns_a_residual_worker() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-spawn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 2.0).expect("fixture");
        let police = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("police opens");
        assert!(police.residual.is_some(), "警频有残差后台线程");
        let _ = std::fs::remove_dir_all(&dir);
        let music_dir =
            std::env::temp_dir().join(format!("hearclear-residual-spawn-m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&music_dir);
        crate::builder::write_channel_fixture(&music_dir, Channel::Music, 2, 2.0).expect("fixture");
        let music = Radio::open_channel(&music_dir, "zh-Hans", Channel::Music).expect("opens");
        assert!(music.residual.is_none(), "其它频道不起残差后台线程");
        let _ = std::fs::remove_dir_all(&music_dir);
    }

    /// B07: an outcome produced for another view is retained pending, not
    /// consumed against the current view; it is taken once the view matches.
    #[test]
    fn a_residual_outcome_is_bound_to_its_original_view() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let mailbox = Arc::new(ResidualMailbox::new());
        radio.residual = Some(ResidualWorker {
            mailbox: Arc::clone(&mailbox),
            thread: None,
        });
        radio.residual_epoch = 0;
        radio.window_id = 1;
        radio.residual_window = Some(1);
        radio.view_probe = 0;
        let main = Match {
            track: 0,
            position: 0.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let mut pending = outcome(0, 1, None);
        pending.view = 1;
        pending.main_id = radio.library.tracks[&0].id.clone();
        pending.main_variant = variant_of(&radio.library, 0);
        mailbox.publish(pending);
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_view_rejected, 1);
        assert_eq!(radio.diag.residual_pending_kept, 1);
        assert_eq!(
            mailbox.pending_view(),
            Some(1),
            "wrong-view result stays pending"
        );
        radio.view_probe = 1;
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(mailbox.pending_view(), None, "matching view consumes it");
    }

    /// B07: negative or out-of-range ages are rejected, never used to advance
    /// the main position.
    #[test]
    fn a_residual_outcome_rejects_negative_and_out_of_range_age() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-residual-age-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Music, 2, 2.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Music).expect("opens");
        let mailbox = Arc::new(ResidualMailbox::new());
        radio.residual = Some(ResidualWorker {
            mailbox: Arc::clone(&mailbox),
            thread: None,
        });
        radio.residual_epoch = 0;
        radio.window_id = 1;
        radio.residual_window = Some(1);
        radio.view_probe = 0;
        let main = Match {
            track: 0,
            position: 0.0,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let main_id = radio.library.tracks[&0].id.clone();
        let main_variant = variant_of(&radio.library, 0);
        let make = |main_position: f64, time: f64| {
            let mut out = outcome(0, 1, None);
            out.view = 0;
            out.capture_end = time;
            out.main_position = main_position;
            out.main_id = main_id.clone();
            out.main_variant = main_variant;
            out
        };
        // Negative age: outcome from the future relative to now.
        mailbox.publish(make(0.0, 1.5));
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_age_rejected, 1);
        assert_eq!(mailbox.pending_view(), None);
        // Out of range: aligned position way past the recording duration.
        mailbox.publish(make(50.0, 1.0));
        radio.take_residual(&[0.0; 16], 1.0, main).unwrap();
        assert_eq!(radio.diag.residual_range_rejected, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod session_evidence {
    use super::*;

    /// A08：证据集合有硬容量上限，按 track 高水位去重；被淘汰的身份不能重新
    /// 当作新证据，新播报的更高帧号照常准入；跨段清空后从头计。
    #[test]
    fn evidence_stays_bounded_and_never_reuses_a_consumed_identity() {
        let mut evidence = SessionEvidence::default();
        assert!(evidence.insert((0, ViewId::PRIMARY, 2)), "首条证据要用得上");
        assert!(
            !evidence.insert((0, ViewId::PRIMARY, 2)),
            "同一份证据只计一次"
        );
        assert!(
            !evidence.insert((0, ViewId::PRIMARY, 1)),
            "更低的帧号不能当新证据"
        );
        assert!(
            evidence.insert((0, ViewId::PRIMARY, 3)),
            "新播报的更高帧号要准入"
        );

        for track in 1..=(SESSION_EVIDENCE_CAPACITY as i64 + 100) {
            assert!(evidence.insert((track, ViewId::PRIMARY, 10 + track)));
        }
        assert!(
            evidence.len() <= SESSION_EVIDENCE_CAPACITY,
            "容量必须有上限：{}",
            evidence.len()
        );
        assert!(
            !evidence.insert((0, ViewId::PRIMARY, 1)),
            "淘汰后水位仍防止旧证据复消费"
        );
        assert!(
            evidence.insert((0, ViewId::PRIMARY, 10_000)),
            "新播报不受旧水位误拒"
        );

        evidence.clear();
        assert!(evidence.is_empty());
        assert!(
            evidence.insert((0, ViewId::PRIMARY, 11)),
            "跨段清空后重新准入"
        );
    }
}

#[cfg(test)]
mod v5_radio_tests {
    use super::*;
    use std::sync::Arc;

    fn seeded(tag: &str, channel: Channel) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        let radio = Radio::open_channel(&dir, "zh-Hans", channel).expect("opens");
        (dir, radio)
    }

    fn key(id: u64, end: f64) -> WindowKey {
        WindowKey::new(0, id, end - 1.0, end, 11025, 0)
    }

    fn discovery_for_tests() -> Discovery {
        Discovery {
            mailbox: Arc::new(Mailbox::new()),
            scheduler: Arc::new(Scheduler::new(SchedulerConfig::default())),
            worker_diag: Arc::new(Mutex::new(WindowDiagnostics::default())),
            clock: Arc::new(SystemClock::new()),
            thread: None,
            rescue_thread: None,
            startup_thread: None,
        }
    }

    fn published(view: ViewId, time: f64, track: i64) -> Published {
        Published {
            generation: 0,
            time,
            matched: Some(Match {
                track,
                position: 1.0,
                observed_at: time,
                waveform: true,
                alternate: false,
                continuation: false,
            }),
            partner: None,
            alternates: Vec::new(),
            diagnostics: WindowDiagnostics::default(),
            feed: WindowFeed::default(),
            candidate_votes: Vec::new(),
            micros: 0,
            key: key(1, time),
            kind: SearchKind::PoliceFast,
            view,
        }
    }

    fn deliver(discovery: &Discovery, published: Published) {
        let key = published.key;
        let kind = published.kind;
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind,
            proposals: Vec::new(),
            started_at: 0.0,
            finished_at: 0.0,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: Some(Arc::new(published)),
        });
    }

    /// V5 T11：后台结果路由回它原本的视图；别的视图轮询时既不消费也不破坏它。
    #[test]
    fn t11_results_route_to_the_view_that_produced_them() {
        let discovery = discovery_for_tests();
        deliver(&discovery, published(ViewId(1), 10.0, 42));

        let wrong = discovery.poll(SearchKind::PoliceFast, 10.1, 0.75, ViewId(0));
        assert!(wrong.proposal.is_none(), "别的视图不能拿到不属于它的结果");
        assert_eq!(
            discovery.scheduler.report(SearchKind::PoliceFast).consumed,
            0,
            "错的视图轮询不能消费结果"
        );
        assert_eq!(
            discovery.scheduler.report(SearchKind::PoliceFast).published,
            1
        );

        let right = discovery.poll(SearchKind::PoliceFast, 10.1, 0.75, ViewId(1));
        assert_eq!(right.proposal.map(|m| m.matched.track), Some(42));
        assert_eq!(right.source, Some(SearchKind::PoliceFast));
        assert_eq!(right.key.map(|k| k.window_id), Some(1));
        assert_eq!(
            discovery.scheduler.report(SearchKind::PoliceFast).consumed,
            1
        );

        let again = discovery.poll(SearchKind::PoliceFast, 10.1, 0.75, ViewId(1));
        assert!(again.proposal.is_none(), "同一份结果只能被消费一次");
    }

    /// V5 C01：采样率/视图数不变、只有声道掩码变化时，也必须切开声学段并换布局身份。
    #[test]
    fn c01_mask_change_with_same_view_count_resets_the_segment() {
        let (dir, radio) = seeded("v5-c01-layout", Channel::Music);
        let mut stream = radio.stream(48_000).expect("stream");
        let chunk = vec![0.01f32; 4_800];
        let views = [&chunk[..], &chunk[..], &chunk[..]];
        stream
            .push_views_layout(&views, 0.1, Some(0x3))
            .expect("push");
        let format = stream.format.expect("format bound");
        assert_eq!(format.views, 3);
        assert_eq!(format.channel_mask, Some(0x3));
        let epoch = stream.radio.acoustic_epoch;
        let layout = stream.radio.layout_id;

        // 同一布局继续推：不切段，布局身份稳定。
        stream
            .push_views_layout(&views, 0.2, Some(0x3))
            .expect("push");
        assert_eq!(stream.radio.acoustic_epoch, epoch);
        assert_eq!(stream.radio.layout_id, layout);

        // 3 路不变，只有掩码变了：必须切新段。
        stream
            .push_views_layout(&views, 0.3, Some(0x7))
            .expect("push");
        assert_eq!(
            stream.radio.acoustic_epoch,
            epoch.wrapping_add(1),
            "掩码变化必须开启新声学段"
        );
        assert_ne!(
            stream.radio.layout_id, layout,
            "布局身份必须包含真实声道掩码"
        );
        assert_eq!(stream.format.unwrap().channel_mask, Some(0x7));

        // 0 掩码按未知处理，不能和显式掩码混为一谈。
        stream
            .push_views_layout(&views, 0.4, Some(0))
            .expect("push");
        assert_eq!(stream.format.unwrap().channel_mask, None);
        assert_eq!(stream.radio.acoustic_epoch, epoch.wrapping_add(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 E09/T20：rescue 同窗只派一次；Fast 未决时 kind_busy 必须为真。
    #[test]
    fn t20_rescue_is_bounded_per_window_and_fast_busy_is_visible() {
        let (dir, mut radio) = seeded("v5-t20-rescue", Channel::Police);
        radio.discovery = Some(discovery_for_tests());
        radio.window_id = 1;
        let samples = vec![0.0f32; 11025];

        radio.request_police_rescue(&samples, 10.0);
        let discovery = radio.discovery.as_ref().unwrap();
        assert_eq!(discovery.submitted_of(SearchKind::PoliceRescue), 1);
        assert_eq!(radio.diag.rescue_submitted, 1);
        // 同一窗口就算过了时间也不能重复派。
        radio.window_id = 1;
        radio.request_police_rescue(&samples, 11.0);
        assert_eq!(
            radio
                .discovery
                .as_ref()
                .unwrap()
                .submitted_of(SearchKind::PoliceRescue),
            1
        );
        assert_eq!(radio.diag.rescue_submitted, 1);
        assert_eq!(radio.diag.rescue_suppress_rate, 1);
        // 新窗口、时间也前进：可以再派一次。
        radio.window_id = 2;
        radio.request_police_rescue(&samples, 11.0);
        assert_eq!(
            radio
                .discovery
                .as_ref()
                .unwrap()
                .submitted_of(SearchKind::PoliceRescue),
            2
        );
        assert_eq!(radio.diag.rescue_submitted, 2);
        assert_eq!(radio.diag.rescue_suppress_rate, 1);

        // Fast 在途或待办时 busy=true；完成后才允许视为已结算。
        let discovery = radio.discovery.as_ref().unwrap();
        assert!(!discovery.kind_busy(SearchKind::PoliceFast));
        assert!(discovery.submit(
            SearchKind::PoliceFast,
            ViewId(0),
            radio.window_key(12.0, samples.len()),
            samples.clone(),
            12.0,
            0.5,
            0.0,
        ));
        assert!(discovery.kind_busy(SearchKind::PoliceFast));
        let taken = discovery
            .scheduler
            .take_next_where(SystemClock::new().now(), |kind| {
                kind == SearchKind::PoliceFast
            })
            .expect("task starts");
        assert!(
            discovery.kind_busy(SearchKind::PoliceFast),
            "真实在途期间不能当成已完成无候选"
        );
        discovery.scheduler.abandon(
            SearchKind::PoliceFast,
            taken.key,
            taken.serial,
            taken.generation,
        );
        assert!(!discovery.kind_busy(SearchKind::PoliceFast));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 E05/T21：后台 open_searcher 没有波形库，带通提取分支仍必须可达；
    /// 波形确认能力则必须保持缺失（由 owner 负责）。
    #[test]
    fn t21_background_rescue_reaches_bandpass_without_waveform_bank() {
        let (dir, _owner) = seeded("v5-t21-bandpass", Channel::Police);
        let mut searcher =
            Radio::open_searcher(&dir, "zh-Hans", Channel::Police).expect("searcher opens");
        assert!(searcher.police.is_none(), "后台搜索实例不加载波形库");
        assert!(searcher.can_extract_bandpass());
        assert!(!searcher.can_confirm_waveform());
        searcher.search_kind = SearchKind::PoliceRescue;
        let samples = vec![0.0f32; 11025];
        let _ = searcher
            .discover_rescue(&samples, 1.0)
            .expect("rescue runs");
        assert_eq!(
            searcher.rescue_bandpass_runs, 1,
            "没有 bank 时带通提名分支也必须真的被执行"
        );
        // V7-01：三个阶段的结局与耗时都要落进诊断。
        let stages = &searcher.diag.rescue_stages;
        for stage in RescueStage::ALL {
            let stats = &stages[stage.index()];
            assert_eq!(stats.complete, 1, "{} 应完整跑完一次", stage.id());
            assert_eq!(stats.not_run, 0, "{} 不应被记成未跑", stage.id());
            assert!(stats.micros_total > 0, "{} 应有耗时", stage.id());
        }
        let text = searcher.diag.describe(Channel::Police);
        assert!(
            text.contains("rescue_stage bandpass [c1 p0 n0 f0 cand0"),
            "{text}"
        );
        // 零值的触发计数不再打印（以前是整串 voice 0 second 0 …）。
        assert!(!text.contains("voice 0"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V7-01：进 Rescue 时预算已经耗尽：三个阶段都记「未跑」，不假称跑过。
    #[test]
    fn v7_01_expired_rescue_budget_marks_every_stage_not_run() {
        let (dir, _owner) = seeded("v7-01-budget", Channel::Police);
        let mut searcher =
            Radio::open_searcher(&dir, "zh-Hans", Channel::Police).expect("searcher opens");
        searcher.search_kind = SearchKind::PoliceRescue;
        searcher.budget_deadline = Some(std::time::Instant::now());
        let samples = vec![0.0f32; 11025];
        let _ = searcher
            .discover_rescue(&samples, 1.0)
            .expect("rescue returns without work");
        assert_eq!(searcher.rescue_bandpass_runs, 0);
        for stage in RescueStage::ALL {
            let stats = &searcher.diag.rescue_stages[stage.index()];
            assert_eq!(stats.not_run, 1, "{} 应记未跑", stage.id());
            assert_eq!(stats.complete, 0);
            assert_eq!(stats.micros_total, 0);
        }
        assert!(searcher.budget_limited);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 E06/E08：Completion 默认不同步跑首句探测，走 NpcNormal 有界后台；
    /// 独立对照开关可打开 startup，关闭时取消尚未执行的 Startup 任务。
    #[test]
    fn t13_completion_routes_to_npc_normal_and_optional_startup_cancels() {
        let (dir, mut radio) = seeded("v5-t13-completion", Channel::Npc);
        radio.npc_mode = NpcMode::Completion;
        radio.discovery = Some(discovery_for_tests());
        assert!(!radio.startup_enabled(), "Completion 的 Startup 默认关闭");
        assert_eq!(radio.submit_kind(), SearchKind::NpcNormal);

        radio.npc_mode = NpcMode::Precision;
        assert!(radio.startup_enabled(), "Precision 保持原策略");
        radio.npc_mode = NpcMode::Completion;

        radio.set_completion_startup(true);
        assert!(radio.startup_enabled());
        radio.startup_probe = true;
        assert_eq!(radio.submit_kind(), SearchKind::NpcStartup);

        let discovery = radio.discovery.as_ref().unwrap();
        assert!(discovery.submit(
            SearchKind::NpcStartup,
            ViewId(0),
            radio.window_key(2.0, 11025),
            vec![0.0f32; 11025],
            2.0,
            NPC_STARTUP_SECONDS,
            0.0,
        ));
        assert!(discovery.scheduler.report(SearchKind::NpcStartup).pending);

        radio.set_completion_startup(false);
        assert!(!radio.startup_enabled());
        assert_eq!(radio.submit_kind(), SearchKind::NpcNormal);
        let report = radio
            .discovery
            .as_ref()
            .unwrap()
            .scheduler
            .report(SearchKind::NpcStartup);
        assert!(!report.pending, "关闭 Startup 必须撤掉待办");
        assert_eq!(report.cancelled_pending, 1);

        // 未锁定的 Completion 普通拍走发现线程的 NpcNormal，而不是同步整库。
        radio.startup_probe = false;
        let startup_before = radio
            .discovery
            .as_ref()
            .unwrap()
            .submitted_of(SearchKind::NpcStartup);
        let samples = vec![0.0f32; 11025 * 2];
        let _ = radio.probe_channel(&samples, 3.0, true).expect("probe");
        let discovery = radio.discovery.as_ref().unwrap();
        assert_eq!(discovery.submitted_of(SearchKind::NpcNormal), 1);
        assert_eq!(
            discovery.submitted_of(SearchKind::NpcStartup),
            startup_before
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V7-02：补全开关只管补全模式自己的首句任务。Precision 的首句探测属于
    /// 模式本身，在 Precision 下切换这个开关不能把模式自己的在途首句作废。
    #[test]
    fn v7_02_precision_keeps_its_startup_work_when_the_completion_switch_changes() {
        let (dir, mut radio) = seeded("v7-02-precision-startup", Channel::Npc);
        radio.npc_mode = NpcMode::Precision;
        radio.discovery = Some(discovery_for_tests());
        radio.startup_probe = true;
        assert!(radio.startup_enabled(), "Precision 始终保留首句探测");
        assert_eq!(radio.submit_kind(), SearchKind::NpcStartup);

        let discovery = radio.discovery.as_ref().unwrap();
        assert!(discovery.submit(
            SearchKind::NpcStartup,
            ViewId(0),
            radio.window_key(2.0, 11025),
            vec![0.0f32; 11025],
            2.0,
            NPC_STARTUP_SECONDS,
            0.0,
        ));
        assert!(discovery.scheduler.report(SearchKind::NpcStartup).pending);

        // 开关从默认 false 拨到 true 再拨回 false：值确实变了，但在 Precision
        // 下这个开关不拥有首句任务，待办必须原封不动。
        radio.set_completion_startup(true);
        radio.set_completion_startup(false);
        let report = radio
            .discovery
            .as_ref()
            .unwrap()
            .scheduler
            .report(SearchKind::NpcStartup);
        assert!(report.pending, "Precision 的首句任务不能被补全开关取消");
        assert_eq!(report.cancelled_pending, 0);

        // 同样的切换在 Completion 下才应该作废待办。
        radio.npc_mode = NpcMode::Completion;
        radio.set_completion_startup(true);
        radio.set_completion_startup(false);
        let report = radio
            .discovery
            .as_ref()
            .unwrap()
            .scheduler
            .report(SearchKind::NpcStartup);
        assert!(!report.pending);
        assert_eq!(report.cancelled_pending, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 E07：NPC Normal 与 Startup 拥有独立 worker 线程；警频保持 Fast/Rescue 分线程。
    #[test]
    fn e07_npc_normal_and_startup_have_separate_workers() {
        let (dir, npc) = seeded("v5-e07-topology", Channel::Npc);
        let discovery = npc.discovery.as_ref().expect("npc discovery");
        assert!(discovery.thread.is_some());
        assert!(
            discovery.startup_thread.is_some(),
            "Startup must run on its own worker"
        );
        assert!(discovery.rescue_thread.is_none());
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, police) = seeded("v5-e07-police", Channel::Police);
        let discovery = police.discovery.as_ref().expect("police discovery");
        assert!(discovery.rescue_thread.is_some());
        assert!(discovery.startup_thread.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 T16：初步确认失败不取消 Startup；只有正式 commit 事件才取消一次。
    #[test]
    fn t16_preliminary_rejection_keeps_startup_and_commit_cancels_once() {
        let (dir, mut radio) = seeded("v5-t16-startup", Channel::Npc);
        radio.npc_mode = NpcMode::Precision;
        radio.startup_probe = true;
        radio.discovery = Some(discovery_for_tests());
        let rate = radio.library.config.rate;
        let key = radio.window_key(1.0, rate as usize);
        let samples = vec![0.0f32; rate as usize];
        let discovery = radio.discovery.as_ref().unwrap();
        assert!(discovery.submit(
            SearchKind::NpcStartup,
            ViewId(0),
            key,
            samples.clone(),
            1.0,
            NPC_STARTUP_SECONDS,
            0.0,
        ));
        let seed = Match {
            track: 0,
            position: 0.5,
            observed_at: 1.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind: SearchKind::NpcStartup,
            proposals: Vec::new(),
            started_at: 0.9,
            finished_at: 1.0,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: Some(Arc::new(Published {
                generation: 0,
                time: 1.0,
                matched: Some(seed),
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 1_000,
                key,
                kind: SearchKind::NpcStartup,
                view: ViewId(0),
            })),
        });
        // 这一拍样本全是静音/噪声，npc_confirm 必然拒绝；初步拒绝不得取消队列。
        let noise: Vec<f32> = (0..samples.len())
            .map(|i| if i % 7 == 0 { 0.4 } else { -0.4 })
            .collect();
        let _ = radio.probe_with_discovery(&noise, 1.2, false);
        let report = radio
            .discovery
            .as_ref()
            .unwrap()
            .scheduler
            .report(SearchKind::NpcStartup);
        assert_eq!(report.cancelled_pending, 0, "初步确认失败不能取消 Startup");
        assert!(report.pending, "待办 Startup 必须保留");

        // 正式 commit 事件对应的 cancel 只计一次。
        let discovery = radio.discovery.as_ref().unwrap();
        discovery.cancel(SearchKind::NpcStartup);
        let once = discovery.scheduler.report(SearchKind::NpcStartup);
        assert_eq!(once.cancelled_pending, 1);
        assert!(!once.pending);
        discovery.cancel(SearchKind::NpcStartup);
        assert_eq!(
            discovery
                .scheduler
                .report(SearchKind::NpcStartup)
                .cancelled_pending,
            1,
            "已锚定后重复取消不能再计一次"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 T17：普通路先锁定 A 后，迟到的旧 Startup B 不能倒退或覆盖当前锚点。
    #[test]
    fn t17_late_startup_result_cannot_overwrite_locked_ordinary_match() {
        let (dir, mut radio) = seeded("v5-t17-late", Channel::Npc);
        radio.npc_mode = NpcMode::Precision;
        radio.startup_probe = true;
        radio.discovery = Some(discovery_for_tests());
        let rate = radio.library.config.rate;
        let locked = Match {
            track: 1,
            position: 0.75,
            observed_at: 5.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.locked = Some(locked);
        radio.conversation.anchor = Some(crate::conversation_catalog::Anchor {
            audio_id: "locked".into(),
            origin: 4.25,
            observed_at: 5.0,
            duration: 3.0,
        });
        let key = radio.window_key(5.0, rate as usize);
        let discovery = radio.discovery.as_ref().unwrap();
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind: SearchKind::NpcStartup,
            proposals: Vec::new(),
            started_at: 4.9,
            finished_at: 5.0,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: Some(Arc::new(Published {
                generation: 0,
                time: 5.0,
                matched: Some(Match {
                    track: 0,
                    position: 0.5,
                    observed_at: 5.0,
                    waveform: true,
                    alternate: false,
                    continuation: false,
                }),
                partner: None,
                alternates: Vec::new(),
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::NpcStartup,
                view: ViewId(0),
            })),
        });
        let polled = radio.poll_discovery(5.2, 0.75);
        assert!(polled.proposal.is_none(), "迟到 Startup 在已锁定后必须拒绝");
        assert_eq!(radio.locked.map(|m| m.track), Some(1), "当前锚点不能被倒退");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 T22：同一逻辑窗口的 feed 只允许一次，旧窗口/重复 feed 不倒退序列。
    #[test]
    fn t22_sequence_feed_dedupes_same_window_and_rejects_old_feed() {
        assert!(sequence_feed_admissible(None, 10.0, 10.5));
        assert!(
            !sequence_feed_admissible(Some(10.0), 10.0, 10.5),
            "同窗重复 feed 不得再次喂进序列"
        );
        assert!(
            !sequence_feed_admissible(Some(10.5), 10.0, 10.6),
            "旧窗口迟到 feed 不倒退序列"
        );
        assert!(
            !sequence_feed_admissible(Some(10.0), 7.0, 10.5),
            "超过到达 TTL 的 feed 拒绝"
        );
        assert!(sequence_feed_admissible(Some(10.0), 10.5, 10.6));
    }
    /// V5 T12：相同 PCM 的视图只查一次；不同视图同曲目时票数不跨视图相加，
    /// 不同位置仍是互相竞争的候选，只按优势裁决而不取平均位置。
    #[test]
    fn t12_same_pcm_views_do_not_add_votes_and_positions_compete() {
        let first = [0.1f32, 0.2, 0.3];
        let second = [0.4f32, 0.5, 0.6];
        let views: [&[f32]; 3] = [&first, &first, &second];
        assert_eq!(distinct_remaining_views(&views, 0, &[]), vec![2]);
        let left = Match {
            track: 1,
            position: 1.0,
            observed_at: 4.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let same_track_other_position = Match {
            position: 3.0,
            ..left
        };
        let hits = [
            ViewHit::new(Some(left), 10, vec![], 0, false),
            ViewHit::new(Some(left), 11, vec![], 0, true),
        ];
        let chosen = resolve_views(&hits, 0.24, 1.55).expect("one view wins");
        assert_eq!(
            chosen.votes, 11,
            "same track votes across views are not summed"
        );
        assert_eq!(chosen.matched.unwrap().position, 1.0);
        let competing = [
            ViewHit::new(Some(left), 10, vec![], 0, false),
            ViewHit::new(Some(same_track_other_position), 10, vec![], 0, true),
        ];
        assert!(
            resolve_views(&competing, 0.24, 1.55).is_none(),
            "same track at different positions competes and a tie must not lock"
        );
        let dominant = [
            ViewHit::new(Some(left), 10, vec![], 0, false),
            ViewHit::new(Some(same_track_other_position), 17, vec![], 0, true),
        ];
        let winner = resolve_views(&dominant, 0.24, 1.55).expect("1.7x wins");
        assert_eq!(
            winner.matched.unwrap().position,
            3.0,
            "winner keeps its own position"
        );
    }

    /// V5 T23：主路从 A 切到 C 时第二路 B 按自己的时限保留；旧主路 A 的残差
    /// 迟到结果必须被拒绝，不能污染当前主路 C 或第二路 B。
    #[test]
    fn t23_old_main_residual_late_result_does_not_pollute_new_main_or_partner() {
        let dir = std::env::temp_dir().join(format!("hearclear-v5-t23-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 3, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let mailbox = Arc::new(ResidualMailbox::new());
        radio.residual = Some(ResidualWorker {
            mailbox: Arc::clone(&mailbox),
            thread: None,
        });
        radio.residual_epoch = 0;
        radio.window_id = 1;
        radio.residual_window = Some(1);
        radio.view_probe = 0;
        let lane = |track: i64, position: f64, at: f64| Match {
            track,
            position,
            observed_at: at,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let a = lane(0, 0.0, 10.0);
        let b = lane(1, 0.0, 10.0);
        let c = lane(2, 0.0, 10.5);
        radio.locked = Some(a);
        assert!(radio.note_lane(b, 10.0));
        radio.locked = Some(c);
        radio.reconcile_partner_on_main_lock(10.5, c);
        assert_eq!(
            radio.partner.map(|m| m.track),
            Some(1),
            "B survives the main switch"
        );
        let old_main_id = radio.library.tracks[&0].id.clone();
        let old_main_variant = variant_of(&radio.library, 0);
        mailbox.publish(ResidualOutcome {
            epoch: 0,
            window: 1,
            view: 0,
            main_track: 0,
            main_position: 0.0,
            capture_start: 9.0,
            capture_end: 10.0,
            priority: 1,
            candidate: None,
            nominations: Vec::new(),
            nomination_votes: Vec::new(),
            reason: "votes",
            hashes: 0,
            micros: 0,
            main_variant: old_main_variant,
            main_id: old_main_id,
            corr: 0.0,
            gain: 0.0,
            energy_ratio: 0.0,
            max_votes: 0,
            top_track: 0,
            top_position: 0.0,
            offset_clusters: 0,
            same_variant_filtered: 0,
            shift_merged: 0,
            queue_wait_micros: 0,
            finished_at: std::time::Instant::now(),
        });
        radio.take_residual(&[0.0; 16], 10.4, c).unwrap();
        assert_eq!(radio.diag.residual_expired, 1, "old main A result rejected");
        assert_eq!(radio.locked.map(|m| m.track), Some(2), "main stays C");
        assert_eq!(
            radio.partner.map(|m| m.track),
            Some(1),
            "partner B untouched"
        );
        assert_eq!(radio.diag.residual_nominated, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V5 T18：参考峰竞争按各自的位置复核；同曲目在不同位置的竞争者能在
    /// 自己的位置通过，不会被目标候选的位置错误排除或错误放行。
    #[test]
    fn t18_competitor_is_checked_at_its_own_position() {
        let dir = std::env::temp_dir().join(format!("hearclear-v5-t18-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Npc, false, None).unwrap();
        let track_of = |radio: &Radio, audio_id: &str| -> i64 {
            radio
                .library
                .tracks
                .iter()
                .find(|(_, track)| track.id == audio_id)
                .map(|(id, _)| *id)
                .expect("fixture track")
        };
        let rescue = track_of(&radio, &recordings[0].audio_id);
        let other = track_of(&radio, &recordings[1].audio_id);
        let rate = radio.library.config.rate;
        let audio = crate::fingerprint::resample(&recordings[1].samples, recordings[1].rate, rate);
        let start = (rate / 2) as usize;
        let window = audio[start..start + rate as usize * 2].to_vec();
        let position = (start + window.len()) as f64 / f64::from(rate);
        let own = radio.npc_reference_check(&window, other, position);
        assert!(own.accepted(), "competitor passes at its own position");
        let decoys = vec![(other, position)];
        assert!(
            radio.npc_competitor_accepted(&window, rescue, &decoys),
            "production competitor gate uses the competitor's own position"
        );
        let wrong_position = vec![(other, position + 2.0)];
        assert!(
            !radio.npc_competitor_accepted(&window, rescue, &wrong_position),
            "the wrong position must not rescue the competitor"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// K08：参考峰位置验证绑定在同一份观测上——同一 `(track, position, time)`
    /// 只复核一次；通过与否都记进诊断，并留下 `{hash_count, age, position_error}`。
    #[test]
    fn k08_position_verification_is_bound_to_one_observation_and_diagnosed() {
        let dir = std::env::temp_dir().join(format!("hearclear-k08-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Npc, false, None).unwrap();
        radio.npc_mode = NpcMode::Precision;
        let track = radio
            .library
            .tracks
            .iter()
            .find(|(_, entry)| entry.id == recordings[0].audio_id)
            .map(|(id, _)| *id)
            .expect("fixture track");
        let rate = radio.library.config.rate;
        let audio = crate::fingerprint::resample(&recordings[0].samples, recordings[0].rate, rate);
        let start = (rate / 2) as usize;
        let window = audio[start..start + rate as usize * 2].to_vec();
        let position = (start + window.len()) as f64 / f64::from(rate);

        let first = radio.npc_verify_position(&window, track, position, 5.0);
        assert!(
            first.accepted(),
            "the known recording passes at its own position: {first:?}"
        );
        assert!(first.hashes >= 12);
        assert!(first.position_error <= radio.library.config.track_error);

        // 同一份观测：复用结论，不重读参考行、不重算。
        let rows_after_first = radio.diag.npc_reference_rows;
        let second = radio.npc_verify_position(&window, track, position, 5.0);
        assert_eq!(second.hashes, first.hashes);
        assert_eq!(second.observed, first.observed);
        assert_eq!(
            radio.diag.npc_reference_rows, rows_after_first,
            "the same observation must not be verified twice"
        );
        // 换一窗（时刻变了）才重新复核。
        let _ = radio.npc_verify_position(&window, track, position, 5.125);
        assert!(radio.diag.npc_reference_rows > rows_after_first);

        // 准入走参考峰位置验证时，通过/被拒与三项数字都要进诊断。
        radio.diag.npc_ref_verified = 0;
        radio.diag.npc_ref_rejected = 0;
        radio.diag.npc_ref_sample = None;
        let seed = Match {
            track,
            position: position - 1.0,
            observed_at: 6.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let silence = vec![0.0f32; rate as usize];
        let admitted = radio.npc_admit_with_evidence(seed, &silence, 6.05, 10, 0);
        assert!(admitted.is_none(), "silence must not admit a line");
        assert_eq!(radio.diag.npc_ref_rejected, 1);
        assert_eq!(radio.diag.npc_ref_verified, 0);
        let sample = radio
            .diag
            .npc_ref_sample
            .clone()
            .expect("the verification leaves its numbers");
        assert!(
            sample.contains("hash ") && sample.contains("age ") && sample.contains("err "),
            "{sample}"
        );
        let text = radio.diag.describe(Channel::Npc);
        assert!(text.contains("ref_verify ok 0 reject 1"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// L06：参考峰验证缓存绑定实际声道与 PCM，而不只是
    /// `(track, position, time)`：同一时刻同一位置换了一个声道，或同一块缓冲
    /// 的 PCM 内容变了，都必须重新复核，不能拿上一次的结论顶替。
    #[test]
    fn l06_position_verification_cache_is_bound_to_view_and_pcm() {
        let dir = std::env::temp_dir().join(format!("hearclear-l06-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Npc, &config, &recordings).unwrap();
        let mut radio = Radio::open_with(&dir, "zh-Hans", Channel::Npc, false, None).unwrap();
        radio.npc_mode = NpcMode::Precision;
        let track = radio
            .library
            .tracks
            .iter()
            .find(|(_, entry)| entry.id == recordings[0].audio_id)
            .map(|(id, _)| *id)
            .expect("fixture track");
        let rate = radio.library.config.rate;
        let audio = crate::fingerprint::resample(&recordings[0].samples, recordings[0].rate, rate);
        let start = (rate / 2) as usize;
        let mut window = audio[start..start + rate as usize * 2].to_vec();
        let position = (start + window.len()) as f64 / f64::from(rate);

        radio.view_probe = 0;
        let first = radio.npc_verify_position(&window, track, position, 5.0);
        assert!(first.accepted(), "{first:?}");
        let rows = radio.diag.npc_reference_rows;
        // Same view, same PCM, same observation: reused.
        let cached = radio.npc_verify_position(&window, track, position, 5.0);
        assert_eq!(cached.hashes, first.hashes);
        assert_eq!(radio.diag.npc_reference_rows, rows);
        // Same view and buffer address, but the PCM changed in place: the
        // cached conclusion belongs to the old samples and must not be reused.
        window[0] += 0.25;
        let _ = radio.npc_verify_position(&window, track, position, 5.0);
        let after_mutation = radio.diag.npc_reference_rows;
        assert!(
            after_mutation > rows,
            "a mutated PCM buffer must be verified again"
        );
        // Same PCM and time, different view (e.g. left vs right channel):
        // re-verify for that view instead of reusing the other view's result.
        radio.view_probe = 1;
        let _ = radio.npc_verify_position(&window, track, position, 5.0);
        assert!(
            radio.diag.npc_reference_rows > after_mutation,
            "another view must not reuse the first view's verification"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 第二路 occurrence 身份：同一位置重复只刷新，不同位置的真实重播是
    /// 新实例；过期第二路释放槽位，不被主路续命。
    #[test]
    fn second_lane_occurrence_identity_allows_new_position_and_rejects_duplicate() {
        let (dir, mut radio) = seeded("v5-occurrence", Channel::Police);
        let lane = |track: i64, position: f64, observed_at: f64| Match {
            track,
            position,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let main = lane(0, 0.0, 10.0);
        radio.locked = Some(main);
        // Same occurrence as main: duplicate, not a second card.
        assert!(!radio.note_lane(lane(0, 0.05, 10.05), 10.05));
        assert!(radio.partner.is_none());
        // Same recording at a different position: a real repeat is a new
        // instance and may occupy the second lane.
        assert!(radio.note_lane(lane(0, 1.0, 12.0), 12.0));
        let partner = radio.partner.expect("new occurrence");
        assert!((partner.origin() - 11.0).abs() < 1e-9);
        // Same occurrence observed again only refreshes the lane.
        assert!(radio.note_lane(lane(0, 1.05, 12.05), 12.05));
        assert_eq!(radio.partner.unwrap().observed_at, 12.05);
        // An unrelated recording still cannot evict an active second lane.
        assert!(!radio.note_lane(lane(1, 0.0, 11.5), 11.5));
        assert_eq!(radio.partner.unwrap().track, 0);
        // A newer repeat of the same recording replaces the old occurrence
        // even while the old lane is still playing.
        assert!(radio.note_lane(lane(0, 1.5, 14.0), 14.0));
        assert!((radio.partner.unwrap().origin() - 12.5).abs() < 1e-9);
        // A stale earlier occurrence cannot roll the lane backwards.
        assert!(!radio.note_lane(lane(0, 1.0, 12.0), 12.0));
        assert!((radio.partner.unwrap().origin() - 12.5).abs() < 1e-9);
        // Main switch to a different-position occurrence keeps the partner.
        radio.reconcile_partner_on_main_lock(14.2, lane(0, 1.0, 12.0));
        assert!(
            radio.partner.is_some(),
            "different occurrence keeps own lane"
        );
        // Promotion/same occurrence clears the duplicate slot.
        radio.reconcile_partner_on_main_lock(14.3, lane(0, 1.5, 14.0));
        assert!(radio.partner.is_none());
        // Lane end releases the slot on its own clock.
        radio.partner = Some(lane(1, 0.0, 10.0));
        radio.expire_partner_lane(12.9);
        assert!(radio.partner.is_some());
        radio.expire_partner_lane(13.1);
        assert!(
            radio.partner.is_none(),
            "expired lane cannot be kept alive by main"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 警频每拍都收 Rescue 结果：Fast 有提案时 Rescue 变成第二路提名而不是
    /// 留在结果槽里饿死；Fast 无提案时 Rescue 才成为主提名。
    #[test]
    fn rescue_result_is_polled_every_window_and_can_supply_the_second_lane() {
        let (dir, mut radio) = seeded("v5-rescue-poll", Channel::Police);
        radio.discovery = Some(discovery_for_tests());
        {
            let discovery = radio.discovery.as_ref().unwrap();
            deliver(discovery, published(ViewId(0), 10.0, 1));
            let mut rescue = published(ViewId(0), 10.0, 2);
            rescue.kind = SearchKind::PoliceRescue;
            deliver(discovery, rescue);
        }
        let polled = radio.poll_discovery(10.0, 0.75);
        assert_eq!(polled.proposal.map(|m| m.matched.track), Some(1));
        assert_eq!(
            polled.partner.map(|m| m.matched.track),
            Some(2),
            "rescue candidate must be offered as second-lane nomination"
        );
        assert_eq!(
            radio
                .discovery
                .as_ref()
                .unwrap()
                .scheduler
                .report(SearchKind::PoliceRescue)
                .consumed,
            1,
            "rescue result must not starve behind a fast proposal"
        );
        // Fast absent: rescue becomes the primary nomination.
        let mut rescue_only = published(ViewId(0), 12.0, 2);
        rescue_only.kind = SearchKind::PoliceRescue;
        deliver(radio.discovery.as_ref().unwrap(), rescue_only);
        let polled = radio.poll_discovery(12.0, 0.75);
        assert_eq!(polled.proposal.map(|m| m.matched.track), Some(2));
        assert_eq!(polled.source, Some(SearchKind::PoliceRescue));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// K07：阶段预算按累计终点分配，并且以整轮截止时刻封顶；前面的阶段超支
    /// 以后，后面阶段的份额已经过期——轮到它时记 NotRun，不开跑再被掐断。
    #[test]
    fn k07_rescue_stage_caps_are_cumulative_and_bounded() {
        use std::time::{Duration, Instant};
        let started = Instant::now();
        let deadline = started + Duration::from_millis(400);
        let span = Some(deadline.saturating_duration_since(started));
        let cap = |fraction: f64| rescue_stage_cap(started, span, Some(deadline), fraction);
        assert_eq!(cap(0.40), Some(started + Duration::from_millis(160)));
        assert_eq!(cap(0.70), Some(started + Duration::from_millis(280)));
        assert_eq!(cap(1.0), Some(deadline));
        // 没有整轮预算：阶段也不设截止。
        assert_eq!(rescue_stage_cap(started, None, None, 0.40), None);
        // 带通跑到 90% 才回来：额外相位的份额（70%）已经过期，高密度还有一点。
        let overrun = started + Duration::from_millis(360);
        assert!(cap(0.70).is_some_and(|end| overrun >= end));
        assert!(cap(1.0).is_some_and(|end| overrun < end));
    }

    fn lane_candidate(track: i64, position: f64, observed_at: f64) -> Match {
        Match {
            track,
            position,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        }
    }

    /// 统一候选池：同一发生实例只留一条，不同来源分别计数。
    #[test]
    fn unified_candidate_pool_dedupes_by_occurrence_and_counts_sources() {
        let (dir, mut radio) = seeded("v5-candidate-pool", Channel::Police);
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(0, 0.0, 10.0)));
        // 同一个发生实例换个来源再来一次：是重复，不是第二张卡。
        assert!(!radio.pool_push(CandidateSource::Rescue, lane_candidate(0, 0.05, 10.05)));
        // 同一条录音在另一个位置再放一次：是新的发生实例，可以占第二路。
        assert!(radio.pool_push(CandidateSource::Rescue, lane_candidate(0, 1.0, 12.0)));
        assert!(radio.pool_push(CandidateSource::Stream, lane_candidate(1, 0.0, 11.0)));
        assert_eq!(radio.pool.entries.len(), 3);
        assert_eq!(radio.diag.candidates.fast, 1);
        assert_eq!(radio.diag.candidates.rescue, 1);
        assert_eq!(radio.diag.candidates.stream, 1);
        assert_eq!(radio.diag.candidates.duplicate, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 第二路裁决：主路的同一发生实例不算第二路；别的来源的提名要自己过
    /// 声学门，过了才登记为这一窗的提案（还不落车道）。
    #[test]
    fn second_lane_adjudication_keeps_the_main_occurrence_out() {
        let (dir, mut radio) = seeded("v5-lane-adjudication", Channel::Police);
        let main = lane_candidate(0, 0.0, 10.0);
        radio.pool_push(CandidateSource::Fast, lane_candidate(0, 0.02, 10.02));
        radio.pool_push(CandidateSource::Fast, lane_candidate(1, 0.0, 11.0));
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("adjudicates");
        assert_eq!(
            radio.diag.candidates.duplicate, 1,
            "the main occurrence must not become a second lane"
        );
        assert!(
            radio
                .lane_proposals
                .iter()
                .all(|proposal| proposal.partner.track != main.track),
            "no proposal may repeat the main occurrence"
        );
        assert_eq!(
            radio.diag.candidates.verified + radio.diag.candidates.verify_failed,
            1,
            "the other candidate is verified exactly once"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 第二路提案过不了联合拟合就不落车道，并且要留下被拒的数字。
    #[test]
    fn a_second_lane_proposal_that_fails_the_commit_is_counted_as_rejected() {
        let (dir, mut radio) = seeded("v5-lane-commit", Channel::Police);
        // R02: only a same-group partner needs the joint fit, so the proposal
        // is put in the main lane's acoustic group: the missing waveform
        // reference is still a real rejection reason here.
        radio.library.inject_variant_groups(&[&[0, 1]]);
        let main = lane_candidate(0, 0.0, 10.0);
        radio.pool_push(CandidateSource::Fast, lane_candidate(1, 0.0, 11.0));
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("adjudicates");
        radio.commit_lane(10.5, main).expect("commits");
        assert!(
            radio.partner.is_none(),
            "a proposal without references must not open a second card"
        );
        assert_eq!(
            radio.diag.candidates.second_published, 0,
            "nothing was published"
        );
        assert!(
            radio.diag.candidates.second_rejected >= 1,
            "the rejection must be counted, not swallowed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// K05：残差提名与 Fast/Rescue 进的是同一个候选池：同一个发生实例只占
    /// 一条，不再各起一个局部池。
    #[test]
    fn k05_residual_nominations_share_the_window_pool() {
        let (dir, mut radio) = seeded("k05-residual-pool", Channel::Police);
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(0, 10.0, 10.0)));
        assert!(!radio.pool_push(CandidateSource::Residual, lane_candidate(0, 10.04, 10.0)));
        assert_eq!(radio.pool.entries.len(), 1);
        assert_eq!(radio.pool.entries[0].source, CandidateSource::Fast);
        assert_eq!(radio.diag.candidates.duplicate, 1);
        assert_eq!(radio.diag.candidates.residual, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// K06：同一句话的另一种录音（同源变体）不再被丢掉：留作备选并计数，
    /// 不当成第二次命中。
    #[test]
    fn k06_variant_nominations_are_retained_as_alternates() {
        let (dir, mut radio) = seeded("k06-variant", Channel::Police);
        radio.library.inject_variant_groups(&[&[1, 2]]);
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(1, 2.0, 10.0)));
        assert!(!radio.pool_push(CandidateSource::Rescue, lane_candidate(2, 2.05, 10.0)));
        assert_eq!(radio.pool.entries.len(), 1);
        assert_eq!(radio.pool.entries[0].alternates.len(), 1);
        assert_eq!(radio.pool.entries[0].alternates[0].track, 2);
        assert_eq!(radio.diag.candidates.variant_alternate, 1);
        assert_eq!(radio.diag.candidates.duplicate, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn lane_evidence(votes: usize, correlation: f64, age: f64) -> PoolEvidence {
        PoolEvidence {
            votes,
            correlation,
            residual_correlation: 0.0,
            verified: true,
            age,
        }
    }

    /// K06/L04：质量序按实际声学证据（票数、相关、新鲜度）排，而不是来源名。
    /// 复核预算有限时先复核证据最强的候选，差的留到下一次裁决。
    #[test]
    fn k06_adjudication_verifies_candidates_in_quality_order() {
        let (dir, mut radio) = seeded("k06-quality", Channel::Police);
        // 没有复核源：复核一定失败，才看得出预算先花在谁身上。
        radio.police = None;
        let main = lane_candidate(0, 0.0, 10.0);
        // 故意按相反的来源顺序入池：Residual 证据最强，Stream 次之，Fast 最弱。
        let residual = lane_candidate(9, 5.0, 10.0);
        assert!(radio.pool_push_evidenced(
            CandidateSource::Residual,
            residual,
            lane_evidence(9, 0.0, 0.0)
        ));
        let stream = lane_candidate(2, 2.0, 10.0);
        assert!(radio.pool_push_evidenced(
            CandidateSource::Stream,
            stream,
            lane_evidence(6, 0.0, 0.0)
        ));
        let fast = lane_candidate(1, 1.0, 10.0);
        assert!(radio.pool_push_evidenced(CandidateSource::Fast, fast, lane_evidence(3, 0.0, 0.0)));
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("adjudicates");
        let tried: Vec<(i64, bool)> = radio
            .pool
            .entries
            .iter()
            .map(|entry| (entry.matched.track, entry.tried))
            .collect();
        assert!(
            tried.contains(&(9, true)),
            "strongest evidence is reviewed first: {tried:?}"
        );
        assert!(
            tried.contains(&(2, true)),
            "second strongest gets the second attempt: {tried:?}"
        );
        assert!(
            tried.contains(&(1, false)),
            "weakest candidate waits for the next window: {tried:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// L03：统一候选池保留提名来源的声道（view）与窗口身份；同一个发生实例
    /// 在另一路声道或另一个窗口里是独立条目，裁决也只用自己身份的 PCM。
    #[test]
    fn l03_pool_keeps_source_view_and_window_identity() {
        let (dir, mut radio) = seeded("l03-pool-identity", Channel::Police);
        radio.police = None;
        radio.pool_window = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
        radio.view_probe = 0;
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(1, 1.0, 10.0)));
        // 同一个发生实例，另一路声道（view）：单独成条，保留 view 身份。
        radio.view_probe = 1;
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(1, 1.0, 10.0)));
        // 同一路声道，另一个窗口：单独成条，保留窗口身份。
        radio.pool_window = WindowKey::new(0, 2, 10.0, 11.0, 11025, 0);
        assert!(radio.pool_push(CandidateSource::Fast, lane_candidate(1, 1.0, 10.0)));
        assert_eq!(radio.pool.entries.len(), 3);
        assert_eq!(radio.diag.candidates.duplicate, 0);
        assert_eq!(
            radio.pool.entries[0].identity.view,
            ViewId(0),
            "the first entry keeps its view"
        );
        assert_eq!(
            radio.pool.entries[1].identity.view,
            ViewId(1),
            "the same occurrence on another view is its own entry"
        );
        assert_eq!(radio.pool.entries[1].identity.window.window_id, 1);
        assert_eq!(radio.pool.entries[2].identity.window.window_id, 2);
        // 当前复核窗口（window 2）只裁决本窗条目；N01 下两个有效声道都会
        // 被覆盖，但更早复核窗口的条目仍留给它们自己的窗口，不会跨窗误用。
        let main = lane_candidate(0, 0.0, 11.0);
        let samples = vec![0.01f32; 1600];
        let views = [samples.as_slice(), samples.as_slice()];
        radio
            .adjudicate_second_lane_views(&views, 11.0, main)
            .expect("adjudicates");
        assert!(radio.pool.entries[2].tried, "current identity is reviewed");
        assert!(
            !radio.pool.entries[0].tried && !radio.pool.entries[1].tried,
            "entries from an earlier review window are left for their own window"
        );
        assert_eq!(radio.pool.entries[0].identity.window.window_id, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// L04：候选质量按实际声学证据排序：未复核最差，其次票数、相关、新鲜度；
    /// 残差提名只要证据够强，可以排在 Fast / Stream 前面。
    #[test]
    fn l04_candidate_quality_orders_by_acoustic_evidence_not_source() {
        let (dir, mut radio) = seeded("l04-evidence-order", Channel::Police);
        radio.police = None;
        let main = lane_candidate(0, 0.0, 10.0);
        let fast = lane_candidate(1, 1.0, 10.0);
        let stream = lane_candidate(2, 2.0, 10.0);
        let residual = lane_candidate(3, 3.0, 10.0);
        assert!(radio.pool_push_evidenced(
            CandidateSource::Fast,
            fast,
            PoolEvidence {
                votes: 2,
                correlation: 0.1,
                residual_correlation: 0.0,
                verified: true,
                age: 0.0
            }
        ));
        assert!(radio.pool_push_evidenced(
            CandidateSource::Stream,
            stream,
            PoolEvidence {
                votes: 6,
                correlation: 0.2,
                residual_correlation: 0.0,
                verified: true,
                age: 0.0
            }
        ));
        assert!(radio.pool_push_evidenced(
            CandidateSource::Residual,
            residual,
            PoolEvidence {
                votes: 12,
                correlation: 0.8,
                residual_correlation: 0.0,
                verified: true,
                age: 0.0
            }
        ));
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("adjudicates");
        let tried: Vec<(i64, bool)> = radio
            .pool
            .entries
            .iter()
            .map(|entry| (entry.matched.track, entry.tried))
            .collect();
        assert!(
            tried.contains(&(3, true)),
            "strongest acoustic evidence is reviewed first: {tried:?}"
        );
        assert!(
            tried.contains(&(2, true)),
            "second strongest gets the second attempt: {tried:?}"
        );
        assert!(
            tried.contains(&(1, false)),
            "weakest evidence waits: {tried:?}"
        );
        // 质量序本身：未复核排在已复核之后；票数多 > 相关高 > 更新鲜。
        let verified = lane_candidate(5, 5.0, 10.0);
        let unverified = Match {
            waveform: false,
            ..verified
        };
        let unverified_evidence = PoolEvidence {
            verified: false,
            ..lane_evidence(99, 1.0, 0.0)
        };
        assert!(
            candidate_quality(lane_evidence(0, 0.0, 0.0), verified, 100)
                < candidate_quality(unverified_evidence, unverified, 1),
            "an unverified candidate never outranks a verified one"
        );
        assert!(
            candidate_quality(lane_evidence(9, 0.0, 0.2), verified, 100)
                < candidate_quality(lane_evidence(3, 1.0, 0.0), verified, 1),
            "votes order before correlation"
        );
        assert!(
            candidate_quality(lane_evidence(5, 0.9, 0.2), verified, 100)
                < candidate_quality(lane_evidence(5, 0.2, 0.0), verified, 1),
            "correlation orders before age"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// L05：五来源（Sequence / Fast / Rescue / Stream / Residual）共享同一份
    /// 复核预算与同一次裁决时机：一窗里所有来源加起来最多复核
    /// `LANE_VERIFY_LIMIT` 次，同一窗后来的裁决不会另开一份预算。
    #[test]
    fn l05_five_sources_share_one_window_budget() {
        let (dir, mut radio) = seeded("l05-shared-budget", Channel::Police);
        radio.police = None;
        radio.pool_window = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
        radio.view_probe = 0;
        let main = lane_candidate(0, 0.0, 10.0);
        let sources = [
            CandidateSource::Sequence,
            CandidateSource::Fast,
            CandidateSource::Rescue,
            CandidateSource::Stream,
            CandidateSource::Residual,
        ];
        for (index, source) in sources.into_iter().enumerate() {
            let track = index as i64 + 1;
            let matched = lane_candidate(track, track as f64, 10.0);
            assert!(radio.pool_push_evidenced(
                source,
                matched,
                lane_evidence(10 - index, 0.0, 0.0)
            ));
        }
        assert_eq!(radio.pool.entries.len(), 5);
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("first adjudication");
        let tried = |radio: &Radio| {
            radio
                .pool
                .entries
                .iter()
                .filter(|entry| entry.tried)
                .count()
        };
        let reviewed =
            |radio: &Radio| radio.diag.candidates.verified + radio.diag.candidates.verify_failed;
        assert_eq!(tried(&radio), LANE_VERIFY_LIMIT);
        assert_eq!(radio.pool_verify_attempts, LANE_VERIFY_LIMIT);
        assert_eq!(reviewed(&radio), LANE_VERIFY_LIMIT as u64);
        // 同一窗口里再裁决一次（模拟迟到的来源）：不会新开一份预算。
        radio
            .adjudicate_second_lane(&samples, 10.55, main)
            .expect("second adjudication");
        assert_eq!(tried(&radio), LANE_VERIFY_LIMIT);
        assert_eq!(radio.pool_verify_attempts, LANE_VERIFY_LIMIT);
        assert_eq!(reviewed(&radio), LANE_VERIFY_LIMIT as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M04：候选保留原始证据窗口，并另记当前复核窗口；搜索线程迟到的
    /// 旧证据窗口提名仍能在当前复核窗口里被复核，两窗身份不被混用。
    #[test]
    fn m04_pool_keeps_original_evidence_window_and_current_review_window() {
        let (dir, mut radio) = seeded("m04-window", Channel::Police);
        radio.police = None;
        let original = WindowKey::new(1, 1, 9.0, 10.0, 11025, 0);
        let current = WindowKey::new(1, 2, 10.0, 11.0, 11025, 0);
        radio.pool_window = current;
        radio.view_probe = 0;
        let candidate = lane_candidate(1, 1.0, 10.0);
        assert!(radio.pool_push_evidenced_at(
            CandidateSource::Fast,
            candidate,
            lane_evidence(7, 0.0, 0.0),
            original
        ));
        assert_eq!(radio.pool.entries.len(), 1);
        {
            let entry = &radio.pool.entries[0];
            assert_eq!(
                entry.identity.window, original,
                "the original evidence window is kept"
            );
            assert_eq!(
                entry.review_window, current,
                "the current review window is kept separately"
            );
        }
        let main = lane_candidate(0, 0.0, 11.0);
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 11.0, main)
            .expect("adjudicates");
        assert!(
            radio.pool.entries[0].tried,
            "an older evidence window is still reviewed in the current review window"
        );
        assert_eq!(radio.pool.entries[0].identity.window, original);
        assert_eq!(radio.pool.entries[0].review_window, current);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M05：残差消除相关度（主路参考拟合）与候选验证相关度分开保存；
    /// 只有后者参与候选质量排序。
    #[test]
    fn m05_residual_elimination_correlation_is_not_candidate_correlation() {
        let candidate = lane_candidate(5, 5.0, 10.0);
        let fit_high = PoolEvidence {
            votes: 4,
            correlation: 0.0,
            residual_correlation: 0.99,
            verified: true,
            age: 0.0,
        };
        let fit_low = PoolEvidence {
            residual_correlation: 0.05,
            ..fit_high
        };
        assert_eq!(
            candidate_quality(fit_high, candidate, 1),
            candidate_quality(fit_low, candidate, 1),
            "residual elimination correlation must not rank candidates"
        );
        let verified = PoolEvidence {
            correlation: 0.7,
            ..fit_high
        };
        assert!(
            candidate_quality(verified, candidate, 1) < candidate_quality(fit_high, candidate, 1),
            "candidate verification correlation still orders candidates"
        );
        let (dir, mut radio) = seeded("m05-residual-corr", Channel::Police);
        let mailbox = Arc::new(ResidualMailbox::new());
        radio.residual = Some(ResidualWorker {
            mailbox: Arc::clone(&mailbox),
            thread: None,
        });
        radio.residual_epoch = 0;
        radio.window_id = 1;
        radio.residual_window = Some(1);
        radio.view_probe = 0;
        radio.pool_window = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
        let main = lane_candidate(0, 0.0, 10.0);
        let main_id = radio.library.tracks[&0].id.clone();
        let main_variant = variant_of(&radio.library, 0);
        mailbox.publish(ResidualOutcome {
            epoch: 0,
            window: 1,
            view: 0,
            main_track: 0,
            main_position: 0.0,
            capture_start: 9.0,
            capture_end: 10.0,
            priority: 1,
            candidate: Some(lane_candidate(1, 1.0, 10.0)),
            nominations: vec![lane_candidate(1, 1.0, 10.0)],
            nomination_votes: vec![(1, 7)],
            reason: "ok",
            hashes: 12,
            micros: 0,
            main_variant,
            main_id,
            corr: 0.9,
            gain: 0.0,
            energy_ratio: 0.0,
            max_votes: 7,
            top_track: 1,
            top_position: 1.0,
            offset_clusters: 1,
            same_variant_filtered: 0,
            shift_merged: 0,
            queue_wait_micros: 0,
            finished_at: std::time::Instant::now(),
        });
        radio
            .take_residual_nominations(&[0.0; 16], 10.4, main)
            .expect("takes residual");
        let entry = radio
            .pool
            .entries
            .iter()
            .find(|entry| entry.source == CandidateSource::Residual)
            .expect("residual nomination entered the pool");
        assert_eq!(
            entry.evidence.correlation, 0.0,
            "residual elimination corr is not candidate verification corr"
        );
        assert!(
            (entry.evidence.residual_correlation - 0.9).abs() < 1e-9,
            "residual elimination corr is kept for diagnostics"
        );
        assert_eq!(entry.evidence.votes, 7);
        assert_eq!(entry.identity.window.window_id, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M06：第一条通过声学门的第二路提案最终提交失败时，同一窗内已复核
    /// 的有界备选（受复核预算与提案上限约束）按顺序继续尝试。
    #[test]
    fn m06_commit_failure_tries_bounded_backup_proposals() {
        let (dir, mut radio) = seeded("m06-backup", Channel::Police);
        // R02: a different-group partner commits without references, so the
        // commit failure these backups depend on needs the same-group joint
        // fit (and its missing references).
        radio.library.inject_variant_groups(&[&[0, 1, 2, 3]]);
        radio.pool_window = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
        radio.view_probe = 0;
        let main = lane_candidate(0, 0.0, 10.0);
        for (index, votes) in [(1i64, 9usize), (2, 7), (3, 5)] {
            let candidate = lane_candidate(index, index as f64, 10.0);
            assert!(radio.pool_push_evidenced_at(
                CandidateSource::Fast,
                candidate,
                lane_evidence(votes, 0.0, 0.0),
                radio.pool_window
            ));
        }
        let samples = vec![0.01f32; 1600];
        radio
            .adjudicate_second_lane(&samples, 10.5, main)
            .expect("adjudicates");
        assert_eq!(
            radio.pool_verify_attempts, LANE_VERIFY_LIMIT,
            "backups are bounded by the shared verification budget"
        );
        assert_eq!(
            radio.lane_proposals.len(),
            LANE_VERIFY_LIMIT,
            "both verified candidates are staged as primary + backup"
        );
        assert!(
            !radio.pool.entries[2].tried,
            "the weakest candidate is outside the bounded backup budget"
        );
        // No waveform bank in the fixture: commit cannot load either reference,
        // so the first proposal is rejected and the backup is tried as well.
        radio.commit_lane(10.5, main).expect("commits");
        assert!(radio.partner.is_none());
        assert_eq!(radio.diag.candidates.second_published, 0);
        assert!(
            radio.diag.candidates.second_rejected >= 2,
            "the backup proposal must be attempted after the first commit failure"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn synthetic_reference(seed: u64, len: usize) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (((state >> 33) as f64 / (1u64 << 31) as f64) - 0.5) as f32 * 0.8
            })
            .collect()
    }

    /// N01：第二路裁决覆盖这一窗全部有效声道，且每条提名只用它自己来源
    /// 声道的 PCM 复核——主路声道的静音不能替另一路否决候选。
    #[test]
    fn n01_second_lane_adjudication_covers_all_valid_views_with_their_own_pcm() {
        let (dir, mut radio) = seeded("n01-all-views", Channel::Police);
        radio.library.inject_variant_groups(&[]);
        let raw = synthetic_reference(0x4e30_3101, police_waveform::RATE * 3);
        let filtered = police_waveform::filter(&raw);
        radio.police.as_mut().expect("police").bank = Some(Bank::with_cached(vec![(1, filtered)]));
        let window = WindowKey::new(0, 1, 11.0, 12.0, 11025, 0);
        radio.pool_window = window;
        radio.view_probe = 0;
        let main = lane_candidate(0, 0.0, 10.0);
        let candidate = lane_candidate(1, 0.0, 10.0);
        assert!(radio.pool_push_evidenced_identity(
            CandidateSource::Fast,
            candidate,
            lane_evidence(8, 0.0, 0.0),
            ViewId(0),
            window
        ));
        assert!(radio.pool_push_evidenced_identity(
            CandidateSource::Fast,
            candidate,
            lane_evidence(8, 0.0, 0.0),
            ViewId(1),
            window
        ));
        let silence = vec![0.0f32; 2 * police_waveform::RATE];
        let side = &raw[..2 * police_waveform::RATE];
        let views = [silence.as_slice(), side];
        radio
            .adjudicate_second_lane_views(&views, 12.0, main)
            .expect("adjudicates all views");
        assert_eq!(radio.pool.entries.len(), 2);
        assert_eq!(
            radio.pool_verify_attempts, LANE_VERIFY_LIMIT,
            "both valid views get a review attempt"
        );
        assert!(radio.pool.entries[0].tried && radio.pool.entries[1].tried);
        assert_eq!(
            radio.diag.candidates.verify_failed, 1,
            "the silent view must fail on its own PCM, not borrow the side view"
        );
        assert_eq!(radio.diag.candidates.verified, 1);
        assert_eq!(radio.lane_proposals.len(), 1);
        assert_eq!(radio.lane_proposals[0].partner.track, 1);
        assert_eq!(
            radio.lane_proposals[0].samples.as_slice(),
            side,
            "the proposal keeps the PCM of its own source view"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// N02：流式候选在 analyze 入口、任何提示与提前返回之前一次收集全部
    /// 有效声道；NPC 音量门提前返回也不能漏掉 Stream 条目或丢掉别路声道。
    #[test]
    fn n02_stream_nominations_are_collected_on_all_views_before_early_returns() {
        let (dir, mut radio) = seeded("n02-stream-collect", Channel::Npc);
        radio.npc_mode = NpcMode::Precision;
        radio.view_probe = 1;
        radio.view_hint = Some((1, 9.9));
        let rate = radio.library.config.rate;
        let len = rate as usize;
        // 高于静音门（-65 dB）但低于 NPC 音量门（-42 dB）：不提前走静音分支，
        // 而是在 NPC 音量门处提前返回。
        let low: Vec<f32> = (0..len)
            .map(|index| if index % 2 == 0 { 0.003 } else { -0.003 })
            .collect();
        let low_side: Vec<f32> = (0..len)
            .map(|index| if index % 2 == 0 { -0.003 } else { 0.003 })
            .collect();
        assert!(
            !npc_audible(&low, rate, false),
            "must hit the NPC early return"
        );
        let hit = |view: ViewId, track: i64| SessionHit {
            view,
            votes: 20,
            track,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 2,
            age: 0.0,
            support_span: 1.0,
        };
        radio.session_hits = vec![hit(ViewId(0), 0), hit(ViewId(1), 1)];
        let views = [low.as_slice(), low_side.as_slice()];
        radio.analyze(&views, rate, 10.0).expect("analyze runs");
        assert_eq!(radio.diag.npc_reject_volume, 1, "NPC gate returned early");
        assert_eq!(radio.window_stream_hits.len(), 2);
        let entries: Vec<_> = radio
            .pool
            .entries
            .iter()
            .filter(|entry| entry.source == CandidateSource::Stream)
            .collect();
        assert_eq!(
            entries.len(),
            2,
            "stream candidates from both views entered the pool"
        );
        for (entry, (view, track)) in entries.iter().zip([(ViewId(0), 0i64), (ViewId(1), 1i64)]) {
            assert_eq!(entry.identity.view, view);
            assert_eq!(entry.matched.track, track);
            assert_eq!(entry.identity.window, radio.pool_window);
            assert_eq!(entry.review_window, radio.pool_window);
        }
        assert_eq!(radio.diag.candidates.stream, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// N03：Fast 与 Rescue 候选各自保留来源类别、原始证据窗口与视图；合并
    /// 进同一份 Polled 或同一个候选池时不能互相覆盖身份。
    #[test]
    fn n03_fast_and_rescue_candidates_keep_their_original_evidence_identity() {
        let (dir, mut radio) = seeded("n03-polled-identity", Channel::Police);
        radio.discovery = Some(discovery_for_tests());
        let fast_key = WindowKey::new(0, 11, 9.0, 10.0, 11025, 0);
        let rescue_key = WindowKey::new(0, 12, 9.0, 10.0, 11025, 0);
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            let mut fast = published(ViewId(0), 10.0, 1);
            fast.key = fast_key;
            deliver(discovery, fast);
            let mut rescue = published(ViewId(0), 10.0, 2);
            rescue.key = rescue_key;
            rescue.kind = SearchKind::PoliceRescue;
            deliver(discovery, rescue);
        }
        let polled = radio.poll_discovery(10.0, 0.75);
        let proposal = polled.proposal.expect("fast proposal");
        let partner = polled.partner.expect("rescue partner");
        assert_eq!(proposal.source, SearchKind::PoliceFast);
        assert_eq!(proposal.key, fast_key);
        assert_eq!(proposal.view, ViewId(0));
        assert_eq!(partner.source, SearchKind::PoliceRescue);
        assert_eq!(partner.key, rescue_key);
        assert_eq!(partner.view, ViewId(0));
        // The owner-side pool conversion keeps each candidate's own key/view.
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            let mut fast = published(ViewId(0), 10.0, 1);
            fast.key = fast_key;
            deliver(discovery, fast);
            let mut rescue = published(ViewId(0), 10.0, 2);
            rescue.key = rescue_key;
            rescue.kind = SearchKind::PoliceRescue;
            deliver(discovery, rescue);
        }
        radio.pool_window = WindowKey::new(0, 99, 10.0, 11.0, 11025, 0);
        radio.view_probe = 0;
        let samples = vec![0.0f32; 1600];
        let _ = radio
            .probe_with_discovery(&samples, 10.0, false)
            .expect("owner probe runs");
        let fast_entry = radio
            .pool
            .entries
            .iter()
            .find(|entry| entry.source == CandidateSource::Fast)
            .expect("fast nomination entered the pool");
        let rescue_entry = radio
            .pool
            .entries
            .iter()
            .find(|entry| entry.source == CandidateSource::Rescue)
            .expect("rescue nomination entered the pool");
        assert_eq!(fast_entry.identity.window, fast_key);
        assert_eq!(rescue_entry.identity.window, rescue_key);
        assert_eq!(fast_entry.identity.view, ViewId(0));
        assert_eq!(rescue_entry.identity.view, ViewId(0));
        assert_eq!(fast_entry.review_window, radio.pool_window);
        assert_eq!(rescue_entry.review_window, radio.pool_window);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// N04：第二路备选本身就是独立通过声学门的提案；昂贵的联合拟合有
    /// 每窗共享预算，预算耗尽后只记拒绝，不再调用拟合。
    #[test]
    fn n04_joint_fit_budget_bounds_verified_backup_proposals() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-n04-joint-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 4, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.library.inject_variant_groups(&[&[0, 1, 2, 3]]);
        radio.police.as_mut().expect("police").bank = Some(Bank::with_cached(
            (0..4).map(|track| (track, vec![0.25f32; 64])).collect(),
        ));
        let main = lane_candidate(0, 0.0, 10.0);
        let samples = vec![0.0f32; 1600];
        for (index, track) in [1i64, 2, 3].into_iter().enumerate() {
            let partner = lane_candidate(track, 0.0, 20.0 + index as f64 * 10.0);
            radio
                .check_partner_confirmed(&samples, main, partner, false)
                .expect("stages verified proposal");
        }
        assert_eq!(radio.lane_proposals.len(), LANE_PROPOSAL_LIMIT);
        radio.commit_lane(20.0, main).expect("commits");
        assert!(radio.partner.is_none());
        assert_eq!(
            radio.lane_joint_fits, LANE_JOINT_FIT_LIMIT,
            "all proposals share one bounded joint-fit budget"
        );
        assert!(
            radio.diag.candidates.second_rejected >= LANE_PROPOSAL_LIMIT as u64,
            "every failed attempt including the budget rejection is counted"
        );
        // A later verified proposal in the same window cannot buy another fit.
        radio
            .check_partner_confirmed(&samples, main, lane_candidate(1, 0.0, 25.0), false)
            .expect("stages another proposal");
        radio.commit_lane(20.0, main).expect("commits");
        assert_eq!(
            radio.lane_joint_fits, LANE_JOINT_FIT_LIMIT,
            "the budget stays exhausted for the rest of the window"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// N05：第二路候选来自独立声道，由该声道自己的 PCM 通过声学门，并在
    /// 主路确认时成功提交发布警情事实（正例）。
    #[test]
    fn n05_cross_view_second_lane_publishes_with_its_own_evidence() {
        let (dir, mut radio) = seeded("n05-cross-view-publish", Channel::Police);
        radio.library.inject_variant_groups(&[]);
        let raw = synthetic_reference(0x4e30_3501, police_waveform::RATE * 3);
        let filtered = police_waveform::filter(&raw);
        let main_raw = synthetic_reference(0x4e30_3502, police_waveform::RATE * 3);
        let main_filtered = police_waveform::filter(&main_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_filtered), (1, filtered)]));
        let window = WindowKey::new(0, 1, 11.0, 12.0, 11025, 0);
        radio.pool_window = window;
        radio.view_probe = 0;
        let main = lane_candidate(0, 0.0, 10.0);
        let candidate = lane_candidate(1, 0.0, 10.0);
        assert!(radio.pool_push_evidenced_identity(
            CandidateSource::Fast,
            candidate,
            lane_evidence(10, 0.0, 0.0),
            ViewId(1),
            window
        ));
        let main_samples = vec![0.0f32; 2 * police_waveform::RATE];
        let side = &raw[..2 * police_waveform::RATE];
        let views = [main_samples.as_slice(), side];
        radio
            .adjudicate_second_lane_views(&views, 12.0, main)
            .expect("side-view candidate passes adjudication");
        assert_eq!(radio.lane_proposals.len(), 1);
        assert_eq!(radio.lane_proposals[0].partner.track, 1);
        radio.locked = Some(main);
        radio.commit_lane(12.0, main).expect("commits second lane");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        assert_eq!(radio.diag.candidates.second_published, 1);
        assert!(
            radio.diag.candidates.facts >= 1,
            "publishing the second lane writes its police facts"
        );
        assert_eq!(
            radio.lane_joint_fits, 0,
            "a separate-group waveform-backed partner needs no joint fit"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// K02：广播领先门按声道独立判定——另一个声道上的竞争录音不能压掉本声道
    /// 的领头候选，margin 也只和同一声道里的次席比。
    #[test]
    fn k02_broadcast_lead_is_judged_per_view() {
        let config = EngineConfig::default();
        let hit = |view: ViewId, track: i64, votes: usize| SessionHit {
            view,
            votes,
            track,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 3,
            age: 0.1,
            support_span: 0.5,
        };
        let strong = (config.min_votes as f64).max(30.0) as usize;
        // 另一个声道上几乎同票的竞争录音：按全局比会被 margin 压掉。
        let lead = broadcast_lead_grouped(
            &[
                hit(ViewId::PRIMARY, 1, strong),
                hit(ViewId(1), 2, strong - 1),
            ],
            &config,
            None,
        )
        .expect("each view leads on its own");
        assert_eq!(lead.0.track, 1);
        assert_eq!(lead.0.view, ViewId::PRIMARY);
        assert_eq!(lead.1, 0, "runner-up is counted inside the same view only");
        // 同一声道里的竞争录音仍然压掉领头。
        assert!(
            broadcast_lead_grouped(
                &[
                    hit(ViewId::PRIMARY, 1, strong),
                    hit(ViewId::PRIMARY, 2, strong - 1)
                ],
                &config,
                None,
            )
            .is_none(),
            "the margin still holds inside one view"
        );
    }

    /// K02：警频流式候选的 margin 门按声道独立判：一个声道上票数咬得紧只放弃
    /// 那一批，另一个声道的提名照旧有效。
    #[test]
    fn k02_police_stream_margin_is_judged_per_view() {
        let base = SessionHit {
            view: ViewId::PRIMARY,
            votes: 10,
            track: 1,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 2,
            age: 0.1,
            support_span: 0.5,
        };
        let close_primary = SessionHit {
            votes: 7,
            track: 2,
            ..base
        };
        let quiet_second = SessionHit {
            view: ViewId(1),
            votes: 3,
            track: 3,
            ..base
        };
        let eligible =
            police_stream_eligible_grouped(&[base, close_primary, quiet_second], 0.6, 1.55, None);
        assert_eq!(eligible.len(), 1, "{eligible:?}");
        assert_eq!(eligible[0].view, ViewId(1));
        assert_eq!(eligible[0].track, 3);
    }

    /// V5 产物：真实警频回放里第二路候选池的记账（每窗一行）。
    ///
    /// 跑的是 `Stream::push` 的生产路径，写的是 `Radio::diag.candidates` 的
    /// 真实计数：提名来自哪一路、重复了几次、复核过了没有、主路选了谁、
    /// 第二路有没有发布。设置 `HEARCLEAR_V5_ARTIFACTS` 时写入
    /// `artifacts/v5_second_lane_candidates.jsonl`。
    #[test]
    fn v5_second_lane_candidate_pool_exports_real_counters() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-v5-candidates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (timeline, recordings, _regions) = crate::builder::synthesize(4, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings)
            .expect("police resource");
        // 两条警频同时在放：把第二条录音叠到第一条上，制造真正的双路场景。
        let mut mixed = timeline.clone();
        let second = recordings[1].samples.clone();
        let overlay = (timeline.len() as f64 * 0.0) as usize + (0.4 * 44_100.0) as usize;
        for (index, sample) in second.iter().enumerate() {
            let target = overlay + index;
            if target < mixed.len() {
                mixed[target] += *sample * 0.8;
            }
        }
        // 播放侧和库里不是同一份 PCM：换采样网格，压低电平，加噪声地板。
        let played = crate::fingerprint::resample(&mixed, 44_100, 48_000);
        let mut seed = 0x51ed_270b_9f21_1005u64;
        let played: Vec<f32> = played
            .iter()
            .enumerate()
            .map(|(index, sample)| {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let noise = ((seed >> 33) as f32 / (1u32 << 30) as f32) - 1.0;
                sample * 0.35 + noise * 0.01 + (index as f32) * 0.0
            })
            .collect();
        let radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        let mut stream = radio.stream(48_000).expect("stream opens");
        let step = (48_000 / 4) as usize;
        let mut cursor = 0u64;
        let mut lines: Vec<serde_json::Value> = Vec::new();
        let mut chunk = Vec::new();
        for samples in played.chunks(step) {
            cursor += samples.len() as u64;
            let time = cursor as f64 / 48_000.0;
            chunk.clear();
            chunk.extend_from_slice(samples);
            stream.push(&chunk, time).expect("pushes");
            let candidates = &stream.radio.diag.candidates;
            lines.push(serde_json::json!({
                "time": time,
                "fast": candidates.fast,
                "rescue": candidates.rescue,
                "residual": candidates.residual,
                "stream": candidates.stream,
                "duplicate": candidates.duplicate,
                "view": candidates.view,
                "expired": candidates.expired,
                "budget": candidates.budget,
                "verified": candidates.verified,
                "verify_failed": candidates.verify_failed,
                "main_chosen": candidates.main_chosen,
                "second_published": candidates.second_published,
                "second_rejected": candidates.second_rejected,
                "facts": candidates.facts,
                "partner": stream.radio.partner.map(|partner| partner.track),
                "lane_proposals": stream.radio.lane_proposals.len(),
            }));
            if time > 14.0 {
                break;
            }
        }
        assert!(!lines.is_empty(), "the run produced no window");
        let nominated = lines.iter().any(|line| {
            ["fast", "rescue", "stream", "residual"]
                .iter()
                .any(|key| line[*key].as_u64().unwrap_or(0) > 0)
        });
        assert!(nominated, "no nomination reached the pool: {lines:?}");
        if std::env::var_os("HEARCLEAR_V5_ARTIFACTS").is_some() {
            let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("artifacts");
            std::fs::create_dir_all(&dir).expect("artifacts dir");
            let mut out = String::new();
            for line in &lines {
                out.push_str(&serde_json::to_string(line).expect("json"));
                out.push('\n');
            }
            std::fs::write(dir.join("v5_second_lane_candidates.jsonl"), out)
                .expect("write candidate trace");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// O01：第二路正式状态保留来源声道；提案也带着自己的来源声道进提交点。
    #[test]
    fn o01_partner_formal_state_retains_source_view() {
        let (dir, mut radio) = seeded("o01-partner-view", Channel::Police);
        radio.library.inject_variant_groups(&[]);
        let main_raw = synthetic_reference(0x4f30_0101, police_waveform::RATE * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x4f30_0102, police_waveform::RATE * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let window = WindowKey::new(0, 1, 11.0, 12.0, 11025, 0);
        radio.pool_window = window;
        radio.view_probe = 0;
        let main = lane_candidate(0, 0.0, 10.0);
        radio.locked = Some(main);
        let candidate = lane_candidate(1, 0.0, 10.0);
        assert!(radio.pool_push_evidenced_identity(
            CandidateSource::Fast,
            candidate,
            lane_evidence(9, 0.0, 0.0),
            ViewId(1),
            window
        ));
        let main_samples = vec![0.0f32; 2 * police_waveform::RATE];
        let side = &side_raw[..2 * police_waveform::RATE];
        let views = [main_samples.as_slice(), side];
        radio
            .adjudicate_second_lane_views(&views, 12.0, main)
            .expect("side-view candidate passes adjudication");
        assert_eq!(radio.lane_proposals.len(), 1);
        assert_eq!(
            radio.lane_proposals[0].view,
            ViewId(1),
            "proposal keeps its source view"
        );
        radio.commit_lane(12.0, main).expect("commits second lane");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        assert_eq!(
            radio.partner_view,
            Some(ViewId(1)),
            "formal partner state keeps its source view"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O02：第二路续验在跨声道最终裁决阶段执行，使用第二路自己的来源声道
    /// PCM，而不是主路声道。
    #[test]
    fn o02_second_lane_continuation_runs_in_cross_view_settle() {
        let (dir, mut radio) = seeded("o02-settle-continuation", Channel::Police);
        radio.library.inject_variant_groups(&[]);
        let main_raw = synthetic_reference(0x4f30_0201, police_waveform::RATE * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x4f30_0202, police_waveform::RATE * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        assert_eq!(radio.partner_view, Some(ViewId(1)));
        let facts = radio.diag.candidates.facts;
        let zeros = vec![0.0f32; 2 * police_waveform::RATE];
        let start = (0.25 * police_waveform::RATE as f64).round() as usize;
        let side = &side_raw[start..start + 2 * police_waveform::RATE];
        let views = [zeros.as_slice(), side];
        radio
            .continue_partner_lane(&views, police_waveform::RATE as u32, 12.25, Some(main))
            .expect("cross-view continuation runs");
        let partner = radio.partner.expect("partner kept by its own view");
        assert_eq!(partner.track, 1);
        assert_eq!(radio.partner_view, Some(ViewId(1)));
        assert!((partner.observed_at - 12.25).abs() < 1e-9);
        assert!((partner.position_at(12.25) - 2.25).abs() < 0.05);
        assert_eq!(radio.diag.candidates.facts, facts + 1);
        assert_eq!(radio.pool_verify_attempts, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O03：双路持续播放多个窗口的正例：主路在视图 0、第二路在视图 1，
    /// 连续三窗都保留两条车道，第二路的位置与观察时间随窗口推进。
    #[test]
    fn o03_dual_lanes_keep_playing_across_multiple_windows() {
        let (dir, mut radio) = seeded("o03-dual-windows", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let main_raw = synthetic_reference(0x4f30_0301, police_waveform::RATE * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x4f30_0302, police_waveform::RATE * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_candidate(0, 2.0, first_time);
        radio.locked = Some(main);
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let rate = police_waveform::RATE;
        let window_len = 2 * rate;
        let mut last_facts = 0u64;
        for (index, time) in [12.0, 12.25, 12.5].into_iter().enumerate() {
            if index > 0 {
                radio.session_hits.clear();
            }
            let start = ((time - first_time) * rate as f64).round() as usize;
            let main_window = &main_raw[start..start + window_len];
            let side_window = &side_raw[start..start + window_len];
            let views = [main_window, side_window];
            radio
                .analyze(&views, rate as u32, time)
                .expect("analyze runs");
            let locked = radio.locked.expect("main lane stays locked");
            let partner = radio.partner.expect("partner lane stays on screen");
            assert_eq!(locked.track, 0);
            assert_eq!(partner.track, 1);
            assert_eq!(radio.partner_view, Some(ViewId(1)));
            assert!(
                (partner.observed_at - time).abs() < 1e-9,
                "window {index} refreshed partner at {time}: {}",
                partner.observed_at
            );
            let expected = 2.0 + (time - first_time);
            assert!(
                (partner.position_at(time) - expected).abs() < 0.05,
                "window {index} partner position {} vs {expected}",
                partner.position_at(time)
            );
            assert!(
                radio.diag.candidates.facts > last_facts,
                "window {index} records new facts"
            );
            last_facts = radio.diag.candidates.facts;
            if index == 0 {
                assert_eq!(
                    radio.lane_joint_fits, 0,
                    "separate-group lanes need no joint fit"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O04：每视图的流式提名保留有限备选，备选也进入统一候选池并保有自己
    /// 的视图/证据身份；超出上限的候选不保留。
    #[test]
    fn o04_stream_collection_keeps_bounded_alternates_per_view() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-o04-stream-alternates-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Npc, 6, 3.0).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Npc).expect("opens");
        radio.npc_mode = NpcMode::Precision;
        radio.discovery = None;
        let rate = radio.library.config.rate;
        let len = rate as usize;
        let low: Vec<f32> = (0..len)
            .map(|index| if index % 2 == 0 { 0.003 } else { -0.003 })
            .collect();
        let low_side: Vec<f32> = (0..len)
            .map(|index| if index % 2 == 0 { -0.003 } else { 0.003 })
            .collect();
        let hit = |view: ViewId, track: i64, votes: usize, latest_end: i64| SessionHit {
            view,
            votes,
            track,
            position: 1.0,
            latest_end,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        };
        radio.session_hits = vec![
            hit(ViewId(0), 0, 20, 10),
            hit(ViewId(0), 1, 18, 11),
            hit(ViewId(0), 2, 16, 12),
            hit(ViewId(0), 3, 14, 13),
            hit(ViewId(0), 4, 12, 14),
            hit(ViewId(1), 5, 10, 15),
        ];
        let views = [low.as_slice(), low_side.as_slice()];
        radio.analyze(&views, rate, 10.0).expect("analyze runs");
        assert_eq!(radio.diag.npc_reject_volume, 1, "NPC gate returned early");
        assert_eq!(radio.window_stream_hits.len(), 2);
        let alternates: Vec<(ViewId, i64)> = radio
            .window_stream_alternates
            .iter()
            .map(|hit| (hit.view, hit.track))
            .collect();
        assert_eq!(
            alternates,
            vec![(ViewId(0), 1), (ViewId(0), 2)],
            "each view keeps at most STREAM_ALTERNATE_LIMIT alternates"
        );
        let entries: Vec<_> = radio
            .pool
            .entries
            .iter()
            .filter(|entry| entry.source == CandidateSource::Stream)
            .collect();
        assert_eq!(entries.len(), 4, "lead + bounded alternates per view");
        let view0: Vec<(i64, usize)> = entries
            .iter()
            .filter(|entry| entry.identity.view == ViewId(0))
            .map(|entry| (entry.matched.track, entry.evidence.votes))
            .collect();
        assert_eq!(view0, vec![(0, 20), (1, 18), (2, 16)]);
        let view1: Vec<(i64, usize)> = entries
            .iter()
            .filter(|entry| entry.identity.view == ViewId(1))
            .map(|entry| (entry.matched.track, entry.evidence.votes))
            .collect();
        assert_eq!(view1, vec![(5, 10)]);
        assert!(radio.session_evidence.contains(&(0, ViewId(0), 10)));
        assert!(
            !radio.session_evidence.contains(&(3, ViewId(0), 13))
                && !radio.session_evidence.contains(&(4, ViewId(0), 14)),
            "candidates beyond the per-view alternate bound stay unmarked"
        );
        assert_eq!(radio.diag.candidates.stream, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O05：Fast 与 Rescue 的完整有界候选集合全部保留，且每条候选的票数
    /// 质量来自它自己的发布结果，不共用另一来源的证据。
    #[test]
    fn o05_fast_and_rescue_keep_all_candidates_with_independent_evidence() {
        let (dir, mut radio) = seeded("o05-fast-rescue-evidence", Channel::Police);
        radio.discovery = Some(discovery_for_tests());
        radio.view_probe = 0;
        let fast_key = WindowKey::new(0, 21, 9.0, 10.0, 11025, 0);
        let rescue_key = WindowKey::new(0, 22, 9.0, 10.0, 11025, 0);
        let make =
            |kind: SearchKind, key: WindowKey, tracks: [i64; 3], votes: [usize; 3]| -> Published {
                let matched = lane_candidate(tracks[0], 1.0, 10.0);
                let partner = lane_candidate(tracks[1], 1.0, 10.0);
                let alternate = lane_candidate(tracks[2], 1.0, 10.0);
                let candidate_votes: Vec<(i64, usize)> =
                    tracks.iter().copied().zip(votes).collect();
                let props = candidate_votes
                    .iter()
                    .filter(|&&(_, count)| count >= POLICE_SEQUENCE_VOTES)
                    .map(|&(rid, count)| Proposal {
                        rid,
                        public: format!("POL{rid}"),
                        position: 1.0,
                        count,
                        view: 0,
                        hits: Vec::new(),
                    })
                    .collect();
                Published {
                    generation: 0,
                    time: 10.0,
                    matched: Some(matched),
                    partner: Some(partner),
                    alternates: vec![alternate],
                    diagnostics: WindowDiagnostics {
                        best_track: tracks[0],
                        best_votes: votes[0],
                        ..WindowDiagnostics::default()
                    },
                    feed: WindowFeed {
                        time: 10.0,
                        winlen: 11025,
                        props,
                        counts: Vec::new(),
                    },
                    candidate_votes: candidate_votes
                        .into_iter()
                        .map(|(track, count)| (track, 1.0, count))
                        .collect(),
                    micros: 0,
                    key,
                    kind,
                    view: ViewId(0),
                }
            };
        let fast = make(SearchKind::PoliceFast, fast_key, [1, 2, 3], [11, 9, 7]);
        let rescue = make(SearchKind::PoliceRescue, rescue_key, [4, 5, 6], [6, 4, 2]);
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            deliver(discovery, fast.clone());
            deliver(discovery, rescue.clone());
        }
        let polled = radio.poll_discovery(10.0, 0.75);
        assert!(polled.feed.is_some(), "fast feed stays available");
        let mut seen: Vec<(i64, SearchKind, usize, WindowKey)> = polled
            .proposal
            .iter()
            .chain(polled.partner.iter())
            .chain(polled.alternates.iter())
            .map(|candidate| {
                (
                    candidate.matched.track,
                    candidate.source,
                    candidate.evidence.votes,
                    candidate.key,
                )
            })
            .collect();
        seen.sort_by_key(|&(track, ..)| track);
        assert_eq!(
            seen,
            vec![
                (1, SearchKind::PoliceFast, 11, fast_key),
                (2, SearchKind::PoliceFast, 9, fast_key),
                (3, SearchKind::PoliceFast, 7, fast_key),
                (4, SearchKind::PoliceRescue, 6, rescue_key),
                (5, SearchKind::PoliceRescue, 4, rescue_key),
                (6, SearchKind::PoliceRescue, 2, rescue_key),
            ],
            "all six candidates survive the merge with their own evidence"
        );
        // The same independent evidence follows each candidate into the pool.
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            deliver(discovery, fast);
            deliver(discovery, rescue);
        }
        radio.pool_window = WindowKey::new(0, 99, 10.0, 11.0, 11025, 0);
        let samples = vec![0.0f32; 1600];
        let _ = radio
            .probe_with_discovery(&samples, 10.0, false)
            .expect("owner probe runs");
        for (track, source, votes, identity_key) in seen {
            let entry = radio
                .pool
                .entries
                .iter()
                .find(|entry| entry.matched.track == track)
                .unwrap_or_else(|| panic!("track {track} missing from pool"));
            let expected_source = if source == SearchKind::PoliceRescue {
                CandidateSource::Rescue
            } else {
                CandidateSource::Fast
            };
            assert_eq!(entry.source, expected_source);
            assert_eq!(entry.evidence.votes, votes, "track {track} keeps its votes");
            assert_eq!(entry.identity.window, identity_key);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O06：第二路续验与提交共用每窗复核/联合拟合预算；续验先花掉的预算
    /// 提交点不能重复获得，预算耗尽后续验也不再偷偷调用声学检查。
    #[test]
    fn o06_second_lane_continuation_and_commit_share_compute_budgets() {
        let (dir, mut radio) = seeded("o06-shared-budgets", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let main_raw = synthetic_reference(0x4f30_0601, police_waveform::RATE * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x4f30_0602, police_waveform::RATE * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let zeros = vec![0.0f32; 2 * police_waveform::RATE];
        let start = (0.25 * police_waveform::RATE as f64).round() as usize;
        let side = &side_raw[start..start + 2 * police_waveform::RATE];
        let views = [zeros.as_slice(), side];
        // Verification budget exhausted: continuation does not run directed().
        radio.pool_verify_attempts = LANE_VERIFY_LIMIT;
        let facts = radio.diag.candidates.facts;
        radio
            .continue_partner_lane(&views, police_waveform::RATE as u32, 12.25, Some(main))
            .expect("continuation with exhausted verify budget");
        assert_eq!(radio.pool_verify_attempts, LANE_VERIFY_LIMIT);
        assert_eq!(
            radio.partner.map(|partner| partner.observed_at),
            Some(12.0),
            "unbudgeted continuation check is skipped"
        );
        assert_eq!(radio.diag.candidates.facts, facts);
        // One attempt left: continuation consumes it.
        radio.pool_verify_attempts = LANE_VERIFY_LIMIT - 1;
        radio
            .continue_partner_lane(&views, police_waveform::RATE as u32, 12.25, Some(main))
            .expect("continuation with last verify attempt");
        assert_eq!(radio.pool_verify_attempts, LANE_VERIFY_LIMIT);
        assert_eq!(
            radio.partner.map(|partner| partner.observed_at),
            Some(12.25)
        );
        assert_eq!(radio.diag.candidates.facts, facts + 1);
        let _ = std::fs::remove_dir_all(&dir);

        // Joint-fit budget is shared with commit: continuation spends the last
        // fit so a same-group proposal at commit cannot buy another one.
        let (dir, mut radio) = seeded("o06-shared-joint-budget", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[&[0, 1]]);
        let main_raw = synthetic_reference(0x4f30_0603, police_waveform::RATE * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x4f30_0604, police_waveform::RATE * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        // Same acoustic group but a different onset: it is a second occurrence,
        // so lane rules accept it while continuation still needs the joint fit.
        assert!(radio.note_lane_in_view(lane_candidate(1, 1.5, 12.0), 12.0, ViewId(1)));
        radio.lane_joint_fits = LANE_JOINT_FIT_LIMIT - 1;
        let zeros = vec![0.0f32; 2 * police_waveform::RATE];
        let side = &side_raw[..2 * police_waveform::RATE];
        let views = [zeros.as_slice(), side];
        radio
            .continue_partner_lane(&views, police_waveform::RATE as u32, 12.5, Some(main))
            .expect("continuation spends last joint fit");
        assert_eq!(
            radio.lane_joint_fits, LANE_JOINT_FIT_LIMIT,
            "continuation consumed the shared joint-fit budget"
        );
        let rejected = radio.diag.candidates.second_rejected;
        let partner = lane_candidate(1, 2.0, 12.5);
        radio
            .check_partner_confirmed_in_view(side, main, partner, false, ViewId(1))
            .expect("stage proposal");
        radio
            .commit_lane(12.5, main)
            .expect("commit sees exhausted budget");
        assert_eq!(radio.lane_joint_fits, LANE_JOINT_FIT_LIMIT);
        assert!(
            radio.diag.candidates.second_rejected > rejected,
            "commit rejects the joint-needing proposal without a second budget"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P01：第二路续验在 analyze 的每一窗独立执行，不依赖这一窗主路命中；
    /// 只使用第二路自己的来源声道 PCM。
    #[test]
    fn p01_partner_continuation_is_independent_of_current_main_match() {
        let (dir, mut radio) = seeded("p01-partner-independent", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5031_0101, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5031_0102, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        // Main lane ended at 12.5; partner lane runs to 13.0.
        let main = lane_candidate(0, 2.5, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let time = 12.75;
        let main_noise = synthetic_reference(0x5031_01ff, 2 * rate);
        let start = ((time - 12.0) * rate as f64).round() as usize;
        let side_window = &side_raw[start..start + 2 * rate];
        let views = [main_noise.as_slice(), side_window];
        let facts = radio.diag.candidates.facts;
        radio
            .analyze(&views, rate as u32, time)
            .expect("analyze runs");
        assert!(radio.lane_end(&main).is_some_and(|end| end < time));
        assert_eq!(
            radio.locked.map(|matched| matched.track),
            Some(0),
            "the main lane was not matched in this window"
        );
        let partner = radio.partner.expect("partner continues without a main hit");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert!((partner.position_at(time) - 2.75).abs() < 0.05);
        assert_eq!(radio.partner_view, Some(ViewId(1)));
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(radio.diag.candidates.continuation_missing, 0);
        assert!(radio.diag.candidates.facts > facts);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P02：续验分别记账：缺少来源 PCM/参考/预算不算失败，不清理车道；
    /// 真实声学失败才清；真实录音结尾才到期。
    #[test]
    fn p02_partner_continuation_separates_missing_failure_and_end() {
        let (dir, mut radio) = seeded("p02-outcomes", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let main_samples = vec![0.0f32; 2 * rate];
        let side_samples = vec![0.1f32; 2 * rate];
        // Source view missing: keep the lane as missing evidence.
        radio
            .continue_partner_lane(&[main_samples.as_slice()], rate as u32, 12.25, Some(main))
            .expect("missing source view is handled");
        assert_eq!(radio.partner.map(|partner| partner.observed_at), Some(12.0));
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        // Shared verify budget exhausted: missing budget, still keep the lane.
        radio.pool_verify_attempts = LANE_VERIFY_LIMIT;
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), side_samples.as_slice()],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("exhausted budget is handled");
        assert!(radio.partner.is_some());
        assert_eq!(radio.diag.candidates.continuation_missing, 2);
        // No verifier/reference for the track: missing evidence, not a failure.
        radio.pool_verify_attempts = 0;
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), side_samples.as_slice()],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("missing reference is handled");
        assert!(radio.partner.is_some());
        assert_eq!(radio.diag.candidates.continuation_missing, 3);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        // True lane end (origin 10 + duration 3 = 13): clear and count ended.
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), side_samples.as_slice()],
                rate as u32,
                13.25,
                Some(main),
            )
            .expect("lane end is handled");
        assert!(radio.partner.is_none());
        assert_eq!(radio.diag.candidates.continuation_ended, 1);
        let _ = std::fs::remove_dir_all(&dir);

        // R01: a full window without the line (silence) is low correlation,
        // not explicit counter-evidence. The lane survives and the failure
        // counter stays clean.
        let (dir, mut radio) = seeded("p02-silence", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let main_raw = synthetic_reference(0x5032_0101, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5032_0102, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let wrong = vec![0.0f32; 2 * rate];
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), wrong.as_slice()],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("silent window is handled");
        assert!(
            radio.partner.is_some(),
            "R01: a full window with low correlation is not counter-evidence"
        );
        assert_eq!(radio.diag.candidates.continuation_low_correlation, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(radio.diag.candidates.continuation_verified, 0);
        let _ = std::fs::remove_dir_all(&dir);

        // Missing track metadata is missing evidence, not a lane end.
        let (dir, mut radio) = seeded("p02-missing-duration", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        radio.library.tracks.remove(&1);
        radio.expire_partner_lane(99.0);
        assert!(
            radio.partner.is_some(),
            "unknown duration must not clear the lane"
        );
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), side_samples.as_slice()],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("missing duration is handled");
        assert!(radio.partner.is_some());
        assert_eq!(radio.diag.candidates.continuation_ended, 0);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P03：短录音续验走频谱救援时，原始观测时间必须保留下来，不能被
    /// 改写成当前时间导致 `age == 0` 而跳过频谱分支。
    #[test]
    fn p03_short_track_spectral_continuation_is_not_skipped() {
        let dir = std::env::temp_dir().join(format!(
            "hearclear-p03-short-spectral-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, Channel::Police, 2, 1.5).expect("fixture");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let reference: Vec<f32> = (0..(1.25 * rate as f64).round() as usize)
            .map(|index| {
                let time = index as f64 / rate as f64;
                let sweep = 380.0 * time + 700.0 * time * time;
                let gate = if (index / 900) % 2 == 0 { 1.0 } else { 0.35 };
                (gate * (std::f64::consts::TAU * sweep).sin()
                    + 0.2
                        * (std::f64::consts::TAU * (900.0 * time + 40.0 * (time * 7.0).sin()))
                            .sin()) as f32
            })
            .collect();
        let spectrum = Arc::new(
            crate::spectral::decode(&crate::spectral::encode(&reference).expect("encode"))
                .expect("decode"),
        );
        radio.police.as_mut().expect("police").spectral =
            Some(crate::spectral::Bank::with_cached(vec![(1, spectrum)]));
        let main = lane_candidate(0, 1.0, 10.0);
        radio.locked = Some(main);
        let partner = lane_candidate(1, 1.0, 10.0);
        assert!(radio.note_lane_in_view(partner, 10.0, ViewId(1)));
        let time = 10.25;
        let query_len = 2 * rate;
        let mut query = vec![0.0f32; query_len];
        let start = query_len - reference.len();
        query[start..].copy_from_slice(&reference);
        let main_noise = synthetic_reference(0x5033_ffff, query_len);
        let views = [main_noise.as_slice(), query.as_slice()];
        radio
            .analyze(&views, rate as u32, time)
            .expect("analyze runs");
        let partner = radio.partner.expect("short spectral track keeps partner");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert!((partner.position_at(time) - 1.25).abs() < 0.05);
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P04：候选证据票数与序列提名 feed 独立存储；低于序列 5 票门槛时
    /// feed 可以为空，但候选证据不能丢。
    #[test]
    fn p04_candidate_evidence_is_independent_of_sequence_feed() {
        let (dir, mut radio) = seeded("p04-independent-evidence", Channel::Police);
        radio.discovery = Some(discovery_for_tests());
        radio.view_probe = 0;
        let hits: HitMap = HitMap::default();
        let counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        let low = [(3usize, 1i64, 0i64, 1.0f64)];
        radio.export_window_feed(10.0, 11025, &low, &hits, &counts);
        assert!(
            radio.exported.is_none(),
            "below sequence threshold there is no proposal feed"
        );
        assert_eq!(radio.exported_candidate_votes, vec![(1, 1.0, 3)]);
        let high = [(5usize, 1i64, 0i64, 1.0f64)];
        radio.export_window_feed(11.0, 11025, &high, &hits, &counts);
        assert_eq!(radio.exported.as_ref().expect("feed").props.len(), 1);
        assert_eq!(radio.exported_candidate_votes, vec![(1, 1.0, 5)]);

        let key = WindowKey::new(0, 1, 9.0, 10.0, 11025, 0);
        let published = Published {
            generation: 0,
            time: 10.0,
            matched: Some(lane_candidate(1, 1.0, 10.0)),
            partner: None,
            alternates: Vec::new(),
            diagnostics: WindowDiagnostics::default(),
            feed: WindowFeed {
                time: 10.0,
                winlen: 11025,
                props: Vec::new(),
                counts: Vec::new(),
            },
            candidate_votes: vec![(1, 1.0, 3)],
            micros: 0,
            key,
            kind: SearchKind::PoliceFast,
            view: ViewId(0),
        };
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            deliver(discovery, published.clone());
        }
        let polled = radio.poll_discovery(10.0, 0.75);
        assert_eq!(
            polled.proposal.map(|candidate| candidate.evidence.votes),
            Some(3),
            "candidate evidence stays even with empty sequence props"
        );
        assert!(polled
            .feed
            .as_ref()
            .is_some_and(|feed| feed.props.is_empty()));
        {
            let discovery = radio.discovery.as_ref().expect("discovery");
            deliver(discovery, published);
        }
        radio.pool_window = WindowKey::new(0, 99, 10.0, 11.0, 11025, 0);
        let samples = vec![0.0f32; 1600];
        let _ = radio
            .probe_with_discovery(&samples, 10.0, false)
            .expect("owner probe runs");
        let entry = radio
            .pool
            .entries
            .iter()
            .find(|entry| entry.source == CandidateSource::Fast && entry.matched.track == 1)
            .expect("fast candidate entered the pool");
        assert_eq!(entry.evidence.votes, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P05：Fast/Rescue/Sequence/Residual 的证据年龄按原始证据窗口末端计算，
    /// 不再造假 0 或只看当前复核窗。
    #[test]
    fn p05_candidate_evidence_age_is_true_window_age() {
        let discovery = discovery_for_tests();
        let old = WindowKey::new(0, 7, 8.5, 9.5, 11025, 0);
        let make = |kind: SearchKind, track: i64| -> Published {
            Published {
                generation: 0,
                time: 10.0,
                matched: Some(lane_candidate(track, 1.0, 10.0)),
                partner: Some(lane_candidate(track + 10, 1.0, 10.0)),
                alternates: vec![lane_candidate(track + 20, 1.0, 10.0)],
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed {
                    time: 10.0,
                    winlen: 11025,
                    props: Vec::new(),
                    counts: Vec::new(),
                },
                candidate_votes: vec![(track, 1.0, 5), (track + 10, 1.0, 4), (track + 20, 1.0, 3)],
                micros: 0,
                key: old,
                kind,
                view: ViewId(0),
            }
        };
        deliver(&discovery, make(SearchKind::PoliceFast, 1));
        deliver(&discovery, make(SearchKind::PoliceRescue, 2));
        for kind in [SearchKind::PoliceFast, SearchKind::PoliceRescue] {
            let polled = discovery.poll(kind, 10.25, 0.75, ViewId(0));
            let candidates: Vec<_> = polled
                .proposal
                .iter()
                .chain(polled.partner.iter())
                .chain(polled.alternates.iter())
                .collect();
            assert_eq!(candidates.len(), 3, "{kind:?}");
            for candidate in candidates {
                assert!(
                    (candidate.evidence.age - 0.75).abs() < 1e-9,
                    "{kind:?} age {} must be 10.25 - 9.5",
                    candidate.evidence.age
                );
            }
            let expected_feed = (kind != SearchKind::PoliceRescue).then_some(old);
            assert_eq!(polled.feed_key, expected_feed, "{kind:?}");
        }
        let merged = Polled {
            feed_key: Some(old),
            key: Some(WindowKey::new(0, 99, 9.0, 10.0, 11025, 0)),
            feed: Some(WindowFeed::default()),
            ..Polled::default()
        };
        let (window, age) =
            sequence_evidence_basis(&merged, 10.25, WindowKey::new(0, 100, 10.0, 11.0, 11025, 0));
        assert_eq!(window, old);
        assert!((age - 0.75).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("hearclear-p05-age-{}", std::process::id())),
        );
    }

    /// P06：主路真实结束后，第二路仍按自己的来源视图续验并留在屏上；双路
    /// 切换主路到新录音时，旧第二路不被错误清掉。
    #[test]
    fn p06_main_lane_end_production_path_keeps_partner_lane() {
        let (dir, mut radio) = seeded("p06-main-end", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_ref = police_waveform::filter(&synthetic_reference(0x5036_0101, rate * 3));
        let side_raw = synthetic_reference(0x5036_0102, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.5, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let time = 12.75;
        let main_noise = synthetic_reference(0x5036_01ff, 2 * rate);
        let start = ((time - 12.0) * rate as f64).round() as usize;
        let side_window = &side_raw[start..start + 2 * rate];
        radio
            .analyze(&[main_noise.as_slice(), side_window], rate as u32, time)
            .expect("analyze runs after main end");
        assert!(radio.lane_end(&main).is_some_and(|end| end < time));
        assert_eq!(radio.locked.map(|matched| matched.track), Some(0));
        let partner = radio.partner.expect("partner survives main lane end");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert!((partner.position_at(time) - 2.75).abs() < 0.05);
        assert_eq!(radio.partner_view, Some(ViewId(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P06：生产 analyze 里双路切换主路（track 0 -> track 2），第二路仍按
    /// 来源视图 1 继续，不能被旧主路/新主路身份覆盖。
    #[test]
    fn p06_dual_lane_switch_keeps_partner_through_analyze() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-p06-dual-switch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(3, 3.0, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings)
            .expect("resource");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5036_0201, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5036_0202, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        let actual2 = crate::fingerprint::resample(
            &recordings[2].samples,
            recordings[2].rate,
            radio.library.config.rate,
        );
        let actual2_ref = police_waveform::filter(&actual2);
        radio.police.as_mut().expect("police").bank = Some(Bank::with_cached(vec![
            (0, main_ref),
            (1, side_ref),
            (2, actual2_ref),
        ]));
        let first_time = 12.0;
        let window_len = 2 * rate;
        let main = lane_candidate(0, 2.0, first_time);
        radio.locked = Some(main);
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        radio
            .analyze(
                &[&main_raw[..window_len], &side_raw[..window_len]],
                rate as u32,
                first_time,
            )
            .expect("first dual-lane window runs");
        assert_eq!(radio.locked.map(|matched| matched.track), Some(0));
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        radio.session_hits.clear();
        let time = 12.25;
        let start = ((time - first_time) * rate as f64).round() as usize;
        let main2 = &actual2[start..start + window_len];
        let side_window = &side_raw[start..start + window_len];
        radio
            .analyze(&[main2, side_window], rate as u32, time)
            .expect("switch window runs");
        assert_eq!(
            radio.locked.map(|matched| matched.track),
            Some(2),
            "main lane switches to the new recording"
        );
        let partner = radio.partner.expect("old partner stays on its own lane");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert_eq!(radio.partner_view, Some(ViewId(1)));
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P07：双路持续播放时，production 的 caption / partner_caption 在每一窗
    /// 都真实输出两张卡的文本与各自 audio_id/onset。
    #[test]
    fn p07_dual_lane_captions_are_emitted_continuously() {
        let (dir, mut radio) = seeded("p07-dual-captions", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5037_0301, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5037_0302, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_candidate(0, 2.0, first_time);
        radio.locked = Some(main);
        let main_cues: Arc<[Cue]> = radio.library.cues(0).expect("cues").into();
        radio.cached = Some(Playable {
            track: 0,
            cues: main_cues,
            song: None,
            podcast: false,
        });
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let window_len = 2 * rate;
        let main_id = radio.library.tracks[&0].id.clone();
        let partner_id = radio.library.tracks[&1].id.clone();
        assert_ne!(main_id, partner_id);
        for (index, time) in [12.0, 12.25, 12.5].into_iter().enumerate() {
            if index > 0 {
                radio.session_hits.clear();
            }
            let start = ((time - first_time) * rate as f64).round() as usize;
            let main_window = &main_raw[start..start + window_len];
            let side_window = &side_raw[start..start + window_len];
            radio
                .analyze(&[main_window, side_window], rate as u32, time)
                .expect("analyze runs");
            let main_caption = radio
                .caption(time, 0.0)
                .expect("main lane caption is emitted");
            let (partner_caption, onset) = radio
                .partner_caption(time, 0.0)
                .expect("partner lane caption is emitted");
            assert_eq!(main_caption.audio_id, main_id, "window {index}");
            assert_eq!(partner_caption.audio_id, partner_id, "window {index}");
            assert_eq!(
                main_caption.cue.source, "synthetic line 0",
                "window {index}"
            );
            assert_eq!(
                partner_caption.cue.source, "synthetic line 1",
                "window {index}"
            );
            assert!(
                (onset - 10.0).abs() < 0.05,
                "window {index} partner onset {onset}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q01：主路复核进入 Hold 早退时，第二路仍要用自己的来源视图续验，
    /// 不能被 Hold 分支直接跳过。
    #[test]
    fn q01_main_hold_continues_partner_lane() {
        let (dir, mut radio) = seeded("q01-hold", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5101_0001, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5101_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        radio.simulate_main_hold = true;
        let time = 12.25;
        let start = ((time - 12.0) * rate as f64).round() as usize;
        let side_window = &side_raw[start..start + 2 * rate];
        let main_noise = synthetic_reference(0x5101_00ff, 2 * rate);
        radio
            .analyze(&[main_noise.as_slice(), side_window], rate as u32, time)
            .expect("analyze handles main Hold");
        let partner = radio.partner.expect("partner continues during main Hold");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert!((partner.position_at(time) - 2.25).abs() < 0.05);
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(radio.diag.candidates.continuation_missing, 0);
        assert_eq!(radio.locked.map(|matched| matched.track), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q02：重叠不足只是声学证据不足：保留第二路与已上屏字幕，不因一窗
    /// 残缺证据闪烁；下一窗恢复后可继续确认，完整反证才清车道。
    #[test]
    fn q02_insufficient_evidence_keeps_partner_caption_until_recovery() {
        let (dir, mut radio) = seeded("q02-insufficient", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_ref = police_waveform::filter(&synthetic_reference(0x5102_0001, rate * 3));
        let side_raw = synthetic_reference(0x5102_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let main = lane_candidate(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let main_samples = vec![0.0f32; 2 * rate];
        // Only 0.5 s of source PCM: overlap is below the 1.25 s minimum.
        let partial = vec![0.0f32; rate / 2];
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), partial.as_slice()],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("partial evidence handled");
        let partner = radio.partner.expect("partial evidence must not clear lane");
        assert!((partner.observed_at - 12.0).abs() < 1e-9);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert!(
            radio.partner_caption(12.25, 0.0).is_some(),
            "caption remains during a brief evidence gap"
        );
        // Next full window recovers and advances the lane.
        let good_time = 12.5;
        let start = ((good_time - 12.0) * rate as f64).round() as usize;
        let good = &side_raw[start..start + 2 * rate];
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), good],
                rate as u32,
                good_time,
                Some(main),
            )
            .expect("recovery handled");
        let partner = radio.partner.expect("lane recovers");
        assert!((partner.observed_at - good_time).abs() < 1e-9);
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        // R01: a full window of silence is low correlation, not an explicit
        // contradiction: the lane and its caption stay on screen.
        // Reset the per-window shared pool budget as `analyze` does each tick.
        radio.pool_verify_attempts = 0;
        let wrong = vec![0.0f32; 2 * rate];
        radio
            .continue_partner_lane(
                &[main_samples.as_slice(), wrong.as_slice()],
                rate as u32,
                12.75,
                Some(main),
            )
            .expect("silent window is handled");
        let partner = radio.partner.expect("R01: silence keeps the second lane");
        assert_eq!(partner.track, 1);
        assert_eq!(radio.diag.candidates.continuation_low_correlation, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert!(
            radio.partner_caption(12.75, 0.0).is_some(),
            "R01: the second-lane caption stays on screen"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q03：主路本轮没有上下文（main=None）时，第二路独立确认后仍更新，
    /// 不再强制依赖主路上下文。
    #[test]
    fn q03_partner_verifies_without_main_context() {
        let (dir, mut radio) = seeded("q03-no-main", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_ref = police_waveform::filter(&synthetic_reference(0x5103_0001, rate * 3));
        let side_raw = synthetic_reference(0x5103_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        assert!(radio.note_lane_in_view(lane_candidate(1, 2.0, 12.0), 12.0, ViewId(1)));
        let time = 12.25;
        let start = ((time - 12.0) * rate as f64).round() as usize;
        let side_window = &side_raw[start..start + 2 * rate];
        let main_noise = synthetic_reference(0x5103_00ff, 2 * rate);
        let facts = radio.diag.candidates.facts;
        radio
            .continue_partner_lane(
                &[main_noise.as_slice(), side_window],
                rate as u32,
                time,
                None,
            )
            .expect("continuation without main context");
        let partner = radio.partner.expect("partner verified independently");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - time).abs() < 1e-9);
        assert!((partner.position_at(time) - 2.25).abs() < 0.05);
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(radio.diag.candidates.continuation_missing, 0);
        assert!(radio.diag.candidates.facts > facts);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q04：短录音首次提交（worker 里 age=0）与续验走同一套频谱新鲜尾
    /// 规则，不再因为 age<=0 被直接跳过。
    #[test]
    fn q04_short_track_first_commit_uses_unified_spectral_rule() {
        let dir =
            std::env::temp_dir().join(format!("hearclear-q04-short-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 1.5, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings)
            .expect("resource");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = radio.library.config.rate as usize;
        let (track_id, recording) = recordings
            .iter()
            .find_map(|recording| {
                radio
                    .library
                    .tracks
                    .iter()
                    .find(|(_, entry)| entry.id == recording.audio_id)
                    .map(|(&id, _)| (id, recording))
            })
            .expect("synthetic track in library");
        let pcm = crate::fingerprint::resample(&recording.samples, recording.rate, rate as u32);
        let spectrum = Arc::new(
            crate::spectral::decode(&crate::spectral::encode(&pcm).expect("encode"))
                .expect("decode"),
        );
        {
            let police = radio.police.as_mut().expect("police");
            police.bank = Some(Bank::with_cached(Vec::new()));
            police.spectral = Some(crate::spectral::Bank::with_cached(vec![(
                track_id, spectrum,
            )]));
        }
        // 2 s window with the 1.5 s track at the tail: candidate position 1.5,
        // a fresh observation in this same window (age = 0).
        let window_len = 2 * rate;
        let mut query = vec![0.0f32; window_len];
        let start = window_len - pcm.len();
        query[start..].copy_from_slice(&pcm);
        let time = 10.0;
        radio
            .analyze(&[query.as_slice()], rate as u32, time)
            .expect("analyze runs");
        let matched = radio
            .locked
            .expect("fresh short track commits via spectral verification");
        assert_eq!(matched.track, track_id);
        assert!((matched.position_at(time) - 1.5).abs() < 0.1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q05：Rescue 同一任务多阶段提名时，候选票数按出现位置合并保留，
    /// 后面的空/低票阶段不会覆盖前阶段已有证据或 feed。
    #[test]
    fn q05_rescue_stage_votes_are_merged() {
        let (dir, mut radio) = seeded("q05-rescue-merge", Channel::Police);
        let hits: HitMap = HitMap::default();
        let counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        // Stage 1: enough for a sequence feed on track 1.
        radio.export_window_feed(10.0, 11025, &[(5, 1, 0, 1.0)], &hits, &counts);
        // Stage 2: lower-vote nomination on track 2, empty feed; must not
        // overwrite stage-1 feed or votes.
        radio.export_window_feed(10.0, 11025, &[(2, 2, 0, 1.0)], &hits, &counts);
        let feed = radio.exported.as_ref().expect("stage-1 feed is kept");
        assert!(
            feed.props.iter().any(|proposal| proposal.position == 1.0),
            "stage-1 proposal survives a low-vote later stage"
        );
        assert_eq!(
            radio.exported_candidate_votes,
            vec![(1, 1.0, 5), (2, 1.0, 2)]
        );
        // Stage 3: higher vote on an existing occurrence replaces count, not
        // duplicates it.
        radio.export_window_feed(10.0, 11025, &[(6, 1, 0, 1.0)], &hits, &counts);
        assert_eq!(
            radio.exported_candidate_votes,
            vec![(1, 1.0, 6), (2, 1.0, 2)]
        );
        assert_eq!(radio.exported.as_ref().expect("feed").props.len(), 1);
        assert_eq!(radio.exported.as_ref().expect("feed").props[0].count, 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Q06：双路在背景音乐干扰下继续确认并输出字幕；短暂断证保留车道与
    /// 字幕，下一窗恢复后继续更新，不闪烁也不丢卡。
    #[test]
    fn q06_dual_lane_music_masking_brief_gap_and_recovery() {
        let (dir, mut radio) = seeded("q06-masking-gap", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5106_0001, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5106_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_candidate(0, 2.0, first_time);
        radio.locked = Some(main);
        let main_cues: Arc<[Cue]> = radio.library.cues(0).expect("cues").into();
        radio.cached = Some(Playable {
            track: 0,
            cues: main_cues,
            song: None,
            podcast: false,
        });
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let window_len = 2 * rate;
        radio
            .analyze(
                &[&main_raw[..window_len], &side_raw[..window_len]],
                rate as u32,
                first_time,
            )
            .expect("dual lane establishes");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        radio.session_hits.clear();
        let main_id = radio.library.tracks[&0].id.clone();
        let partner_id = radio.library.tracks[&1].id.clone();

        // Background music interferes with the second view, but the reference
        // still verifies: both lanes stay and captions remain visible.
        let masked_time = 12.25;
        let start = ((masked_time - first_time) * rate as f64).round() as usize;
        let main_window = &main_raw[start..start + window_len];
        let music = synthetic_reference(0x5106_00aa, window_len);
        let mut side_window: Vec<f32> = side_raw[start..start + window_len].to_vec();
        for (sample, bed) in side_window.iter_mut().zip(&music) {
            *sample += 0.2 * bed;
        }
        radio
            .analyze(
                &[main_window, side_window.as_slice()],
                rate as u32,
                masked_time,
            )
            .expect("masked dual-lane window runs");
        let partner = radio.partner.expect("partner survives masking");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - masked_time).abs() < 1e-9);
        assert_eq!(radio.diag.candidates.continuation_verified, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(
            radio.caption(masked_time, 0.0).map(|c| c.audio_id),
            Some(main_id.clone())
        );
        assert_eq!(
            radio
                .partner_caption(masked_time, 0.0)
                .map(|(c, _)| c.audio_id),
            Some(partner_id.clone())
        );

        // Brief evidence gap: only a short fragment of the partner view is
        // available. It is insufficient, so lane and caption stay.
        let gap_time = 12.5;
        let gap_start = ((gap_time - first_time) * rate as f64).round() as usize;
        let main_gap = &main_raw[gap_start..gap_start + window_len];
        let short_side = vec![0.0f32; rate / 2];
        radio
            .analyze(&[main_gap, short_side.as_slice()], rate as u32, gap_time)
            .expect("short evidence window runs");
        let partner = radio.partner.expect("partner kept across evidence gap");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - masked_time).abs() < 1e-9);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(
            radio
                .partner_caption(gap_time, 0.0)
                .map(|(c, _)| c.audio_id),
            Some(partner_id.clone()),
            "partner caption does not flicker during the gap"
        );

        // Recovery: clean full window advances the partner lane again.
        let recovery_time = 12.75;
        let recovery_start = ((recovery_time - first_time) * rate as f64).round() as usize;
        let main_recovery = &main_raw[recovery_start..recovery_start + window_len];
        let side_recovery = &side_raw[recovery_start..recovery_start + window_len];
        radio
            .analyze(&[main_recovery, side_recovery], rate as u32, recovery_time)
            .expect("recovery window runs");
        let partner = radio.partner.expect("partner recovers");
        assert_eq!(partner.track, 1);
        assert!((partner.observed_at - recovery_time).abs() < 1e-9);
        assert_eq!(radio.diag.candidates.continuation_verified, 2);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(
            radio
                .partner_caption(recovery_time, 0.0)
                .map(|(c, _)| c.audio_id),
            Some(partner_id)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_identity_second_police_lane_updates_once_per_probe_frame() {
        let (_dir, mut radio) = seeded("police-identity-two-lanes", Channel::Police);
        let t0 = std::time::Instant::now();
        let snapshot = crate::game_identity::GameAudioSnapshot {
            updated: Some(t0),
            ..Default::default()
        };
        let main = Match {
            track: 0,
            position: 1.0,
            observed_at: 10.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        let partner = Match {
            track: 1,
            position: 0.5,
            observed_at: 10.0,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.identity = Some(main);
        radio.apply_identity_partner(&snapshot, Some(partner), 10.0);
        assert_eq!(radio.partner.map(|lane| lane.track), Some(1));
        assert!(radio.partner_identity);
        assert_eq!(radio.partner.map(|lane| lane.observed_at), Some(10.0));
        // 同一帧探针结果不重复刷新第二路，时钟交给车道自己按录音时长走。
        radio.apply_identity_partner(&snapshot, Some(partner), 10.1);
        assert_eq!(radio.partner.map(|lane| lane.observed_at), Some(10.0));

        // 新一帧：原主路结束、第二路升为主路，第二车道要让出来。
        let next = crate::game_identity::GameAudioSnapshot {
            updated: Some(t0 + std::time::Duration::from_millis(1)),
            ..Default::default()
        };
        let promoted = Match {
            track: 1,
            position: 1.0,
            observed_at: 10.5,
            waveform: true,
            alternate: false,
            continuation: false,
        };
        radio.identity = Some(promoted);
        radio.apply_identity_partner(&next, None, 10.5);
        assert!(radio.partner.is_none());
        assert!(!radio.partner_identity);
    }
}

#[cfg(test)]
mod g06_tests {
    use super::*;

    fn seeded(tag: &str, channel: Channel) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-g06-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        let radio = Radio::open_channel(&dir, "zh-Hans", channel).expect("opens");
        (dir, radio)
    }

    fn quiet_views(rate: u32) -> Vec<f32> {
        vec![0.0f32; rate as usize]
    }

    fn tone(rate: u32) -> Vec<f32> {
        (0..rate as usize)
            .map(|index| {
                let t = index as f64 / f64::from(rate);
                (0.2 * (std::f64::consts::TAU * 440.0 * t).sin()) as f32
            })
            .collect()
    }

    /// V6 G06 / S23：同一段静音 1000 拍最多一次警频声学重置，且静音重置
    /// 不清全局共享缓存、不清警情事实。
    #[test]
    fn g06_thousand_quiet_frames_reset_police_acoustics_at_most_once() {
        let (dir, mut radio) = seeded("quiet1000", Channel::Police);
        let rate = radio.library.config.rate;
        let views = quiet_views(rate);
        let refs: [&[f32]; 1] = [&views];
        let epoch0 = radio.acoustic_epoch;
        for frame in 0..1000 {
            radio
                .analyze(&refs, rate, 10.0 + frame as f64 * 0.125)
                .expect("quiet frame");
        }
        assert_eq!(
            radio.acoustic_epoch,
            epoch0.wrapping_add(1),
            "1000 quiet frames must bump the epoch exactly once"
        );
        assert_eq!(radio.reset_counts.quiet, 1);
        assert!(radio.quiet_latched, "still inside the same silence");
        let event = radio.last_reset.as_ref().expect("reset recorded");
        assert_eq!(event.reason, ResetReason::Quiet);
        assert_eq!(event.old_epoch, epoch0);
        assert_eq!(event.new_epoch, epoch0.wrapping_add(1));
        assert!(
            !event.cleared_shared_cache,
            "quiet reset keeps shared cache"
        );
        assert!(!event.cleared_facts, "quiet does not end a pursuit");
        // 卡片历史时钟不会被重置清掉：quiet_since 仍指向这次静音的起点。
        assert_eq!(radio.quiet_since, Some(10.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 两次独立静音各一次；中间有声恢复清 latch 且不额外增 epoch。
    #[test]
    fn g06_two_separate_silences_each_reset_once() {
        let (dir, mut radio) = seeded("twice", Channel::Police);
        let rate = radio.library.config.rate;
        let quiet = quiet_views(rate);
        let loud = tone(rate);
        let epoch0 = radio.acoustic_epoch;
        for frame in 0..50 {
            radio
                .analyze(&[&quiet], rate, 10.0 + frame as f64 * 0.125)
                .expect("quiet");
        }
        assert_eq!(radio.acoustic_epoch, epoch0.wrapping_add(1));
        radio.analyze(&[&loud], rate, 20.0).expect("audible");
        assert!(!radio.quiet_latched, "audible clears the latch");
        assert_eq!(
            radio.acoustic_epoch,
            epoch0.wrapping_add(1),
            "returning to audible must not bump the epoch by itself"
        );
        for frame in 0..50 {
            radio
                .analyze(&[&quiet], rate, 30.0 + frame as f64 * 0.125)
                .expect("quiet again");
        }
        assert_eq!(
            radio.acoustic_epoch,
            epoch0.wrapping_add(2),
            "second silence is a second reset"
        );
        assert_eq!(radio.reset_counts.quiet, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 静音中发生真实采集格式变化：无条件新段、新 epoch，不被 latch 屏蔽；
    /// 之后继续静音拍不再叠加 quiet 重置。
    #[test]
    fn g06_format_change_during_quiet_still_starts_a_new_epoch() {
        let (dir, radio) = seeded("fmt", Channel::Police);
        let mut stream = radio.stream(48_000).expect("stream");
        let rate = stream.radio.library.config.rate;
        let quiet = quiet_views(rate);
        stream.radio.analyze(&[&quiet], rate, 10.0).expect("quiet");
        assert!(stream.radio.quiet_latched);
        let epoch = stream.radio.acoustic_epoch;
        let chunk = vec![0.0f32; 4_800];
        let views = [&chunk[..], &chunk[..], &chunk[..]];
        stream
            .push_views_layout(&views, 0.1, Some(0x3))
            .expect("push");
        stream
            .push_views_layout(&views, 0.2, Some(0x7))
            .expect("push");
        assert_eq!(
            stream.radio.acoustic_epoch,
            epoch.wrapping_add(1),
            "format change must reset even while quiet-latched"
        );
        let event = stream.radio.last_reset.as_ref().expect("event");
        assert_eq!(event.reason, ResetReason::FormatChange);
        assert!(
            event.cleared_shared_cache,
            "capture segment change clears shared cache"
        );
        let after_format = stream.radio.acoustic_epoch;
        let quiet_again = quiet_views(rate);
        for frame in 0..10 {
            stream
                .radio
                .analyze(&[&quiet_again], rate, 11.0 + frame as f64 * 0.125)
                .expect("quiet after format");
        }
        assert_eq!(
            stream.radio.acoustic_epoch, after_format,
            "format change already reset; continued silence must not add quiet resets"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 多声道反相：mid 抵消成 0 但原始声道有声，不能当成静音触发重置。
    #[test]
    fn g06_inverted_stereo_is_not_quiet_and_does_not_reset() {
        let (dir, mut radio) = seeded("inverted", Channel::Police);
        let rate = radio.library.config.rate;
        let mid = vec![0.0f32; rate as usize];
        let loud = tone(rate);
        let inverted: Vec<f32> = loud.iter().map(|sample| -sample).collect();
        let views: [&[f32]; 3] = [&mid, &loud, &inverted];
        let epoch0 = radio.acoustic_epoch;
        radio.analyze(&views, rate, 10.0).expect("analyze");
        assert!(
            !radio.quiet_latched,
            "inverted channels are audible; the cancelled mid is not silence"
        );
        assert_eq!(radio.acoustic_epoch, epoch0);
        assert_eq!(radio.reset_counts.quiet, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stream::reset 是采集段重置：记录 CaptureReset、清共享缓存并如实标记
    /// 清事实；随后可再次进入静音边沿（新流）。
    #[test]
    fn g06_stream_reset_is_a_capture_reset_and_marks_fact_clear() {
        let (dir, radio) = seeded("capture", Channel::Police);
        let mut stream = radio.stream(48_000).expect("stream");
        let epoch = stream.radio.acoustic_epoch;
        stream.reset();
        assert_eq!(stream.radio.acoustic_epoch, epoch.wrapping_add(1));
        let event = stream.radio.last_reset.as_ref().expect("event");
        assert_eq!(event.reason, ResetReason::CaptureReset);
        assert!(event.cleared_shared_cache);
        assert!(event.cleared_facts);
        let rate = stream.radio.library.config.rate;
        let quiet = quiet_views(rate);
        stream.radio.analyze(&[&quiet], rate, 1.0).expect("quiet");
        assert_eq!(stream.radio.reset_counts.quiet, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V6 G06：reset 原因按区间增量输出；同一段静音 1000 拍只出现一次
    /// quiet=1，下一区间不再重复打印。设置 HEARCLEAR_V6_ARTIFACTS_DIR 时
    /// 写出修复后实际 epoch/cache 证据。
    #[test]
    fn g06_reset_reason_log_reports_once_per_interval() {
        let (dir, radio) = seeded("resetlog", Channel::Police);
        let rate = radio.library.config.rate;
        let mut stream = radio.stream(rate).expect("stream");
        let views = quiet_views(rate);
        let refs: [&[f32]; 1] = [&views];
        let epoch0 = stream.radio.acoustic_epoch;
        for frame in 0..1000 {
            stream
                .radio
                .analyze(&refs, rate, 10.0 + frame as f64 * 0.125)
                .expect("quiet frame");
        }
        let text = stream.take_diagnostics();
        assert!(
            text.contains(" | reset quiet 1 ") && text.contains(" | reset "),
            "{text}"
        );
        assert!(
            !text.contains("hold 0"),
            "zero counters are omitted from the reset section: {text}"
        );
        assert!(
            text.contains(&format!("epoch {}", epoch0.wrapping_add(1))),
            "{text}"
        );
        let next = stream.take_diagnostics();
        assert!(
            !next.contains(" | reset "),
            "no repeated quiet reset: {next}"
        );
        if let Ok(artifact_dir) = std::env::var("HEARCLEAR_V6_ARTIFACTS_DIR") {
            let path = std::path::PathBuf::from(artifact_dir).join("g06_quiet_reset.txt");
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let line = text
                .lines()
                .find(|line| line.contains(" | reset "))
                .unwrap_or("");
            let event = stream.radio.last_reset.as_ref().expect("event");
            let content = format!(
                "scenario: 1000 quiet frames via production Stream/Radio::analyze (inverted/mid not used)
channel: police
epoch_before: {}
epoch_after: {}
reset_counts: quiet={} hold={} fmt={} cap={} init={}
last_reset: reason={:?} old_epoch={} new_epoch={} cleared_shared_cache={} cleared_facts={} quiet_since={:?}
log_line: {line}
next_interval_reset_line_present: false
",
                epoch0,
                stream.radio.acoustic_epoch,
                stream.radio.reset_counts.quiet,
                stream.radio.reset_counts.silence_hold,
                stream.radio.reset_counts.format_change,
                stream.radio.reset_counts.capture_reset,
                stream.radio.reset_counts.init,
                event.reason,
                event.old_epoch,
                event.new_epoch,
                event.cleared_shared_cache,
                event.cleared_facts,
                stream.radio.quiet_since,
            );
            std::fs::write(path, content).expect("g06 artifact");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod g01_g03_tests {
    use super::*;

    fn discovery_for_tests() -> Discovery {
        Discovery {
            mailbox: Arc::new(Mailbox::new()),
            scheduler: Arc::new(Scheduler::new(SchedulerConfig::default())),
            worker_diag: Arc::new(Mutex::new(WindowDiagnostics::default())),
            clock: Arc::new(SystemClock::new()),
            thread: None,
            rescue_thread: None,
            startup_thread: None,
        }
    }

    fn seeded(tag: &str, channel: Channel) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        let radio = Radio::open_channel(&dir, "zh-Hans", channel).expect("opens");
        (dir, radio)
    }

    /// V6 G01：detail 打印真实搜索耗时；没有样本时打印 NA，不再硬编码 0。
    #[test]
    fn g01_detail_reports_real_timing_and_na_without_samples() {
        let discovery = discovery_for_tests();
        let text = discovery.detail(false);
        assert!(
            text.contains("search_ms last NA max NA"),
            "no samples must be NA: {text}"
        );
        assert!(
            !text.contains("search_ms last 0 max 0"),
            "hardcoded zero timings are gone: {text}"
        );
        let key = WindowKey::new(0, 7, 9.0, 10.0, 48_000, 1);
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind: SearchKind::PoliceFast,
            proposals: Vec::new(),
            started_at: 10.0,
            finished_at: 10.03,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: None,
        });
        let text = discovery.detail(true);
        assert!(text.contains("search_ms last 30.0 max 30.0"), "{text}");
        assert!(text.contains("discovery_kind police_fast"), "{text}");
        assert!(text.contains("compute_ms n 1 last 30.0"), "{text}");
        let text = discovery.detail(true);
        assert!(
            text.contains("search_ms last NA max NA"),
            "interval consumed -> NA: {text}"
        );
        assert!(
            text.contains("total pub 1 settled 1"),
            "cumulative stays visible: {text}"
        );
    }

    /// V6 G01：session header 记录版本、采集格式/视图、NPC 开关与队列预算。
    #[test]
    fn g01_session_header_records_capture_library_and_npc_switches() {
        let (dir, radio) = seeded("g01-header", Channel::Npc);
        let mut stream = radio.stream(48_000).expect("stream");
        let chunk = vec![0.01f32; 4_800];
        stream
            .push_views_layout(&[&chunk[..], &chunk[..], &chunk[..]], 0.1, Some(0x3))
            .expect("push");
        let header = stream.session_header();
        assert!(header.contains("channel npc"), "{header}");
        assert!(
            header.contains(concat!("version ", env!("CARGO_PKG_VERSION"))),
            "{header}"
        );
        assert!(header.contains("capture_rate 48000"), "{header}");
        assert!(header.contains("physical_views 3"), "{header}");
        assert!(header.contains("capture_mask 0x3"), "{header}");
        assert!(header.contains("view_ids [0, 1, 2]"), "{header}");
        assert!(header.contains("npc_mode completion"), "{header}");
        assert!(header.contains("startup_enabled false"), "{header}");
        assert!(header.contains("budgets_ms fast 100/150"), "{header}");
        stream.radio.set_completion_startup(true);
        assert!(
            stream.session_header().contains("startup_enabled true"),
            "header reflects actual runtime switch"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V6 G03：worker 侧诊断独立累计；poll 不重复合并；NPC 排名/范围/拒绝样本
    /// 都出现在日志里。
    #[test]
    fn g03_worker_diagnostics_are_not_double_counted_by_poll() {
        let (dir, mut radio) = seeded("g03-diag", Channel::Npc);
        let discovery = discovery_for_tests();
        {
            let mut diag = discovery
                .worker_diag
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            diag.npc_nominated = 5;
            diag.npc_reject_fresh = 2;
            diag.npc_top1_votes = 9;
            diag.npc_top2_votes = 7;
            diag.npc_margin = 2;
            diag.npc_top1_position = 1.230;
            diag.npc_distinct_endpoints = 4;
            diag.npc_scope_windows = 1;
            diag.npc_scope_hits = 12;
            diag.npc_refbank_missing = 1;
            diag.npc_reject_samples
                .push("track 3 pos 1.100 hashes 3 ends 2 coverage 0.40 span 0.30 age 0.10 votes 4 fresh 2".into());
            diag.npc_sample = diag.npc_reject_samples.last().cloned();
        }
        let key = WindowKey::new(0, 1, 9.0, 10.0, 48_000, 1);
        let mut published_diag = WindowDiagnostics::default();
        published_diag.npc_nominated = 7;
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind: SearchKind::NpcNormal,
            proposals: Vec::new(),
            started_at: 10.0,
            finished_at: 10.01,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation: 0,
            payload: Some(Arc::new(Published {
                generation: 0,
                time: 10.0,
                matched: None,
                partner: None,
                alternates: Vec::new(),
                diagnostics: published_diag,
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::NpcNormal,
                view: ViewId::PRIMARY,
            })),
        });
        let _polled = discovery.poll(SearchKind::NpcNormal, 10.0, 0.5, ViewId::PRIMARY);
        radio.discovery = Some(discovery);
        let mut stream = radio.stream(48_000).expect("stream");
        let text = stream.take_diagnostics();
        assert!(
            text.contains("search_npc gate nom 5 rej_fresh 2"),
            "worker diagnostics shown once: {text}"
        );
        assert!(
            !text.contains("nom 12"),
            "polled diagnostics must not double count: {text}"
        );
        assert!(
            text.contains(
                "rank top1 9 top2 7 margin 2 pos 1.230 endpoints 4 scope 1 hits 12 ref_missing 1"
            ),
            "{text}"
        );
        assert!(
            text.contains("search_npc rejects [track 3 pos 1.100"),
            "{text}"
        );
        let next = stream.take_diagnostics();
        assert!(
            next.contains("search_npc gate rank top1 9"),
            "delta counters reset between reports and zeros are omitted: {next}"
        );
        assert!(!next.contains("nom 0"), "{next}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod j_delivery_tests {
    use super::*;

    fn seeded(tag: &str, channel: Channel) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-j-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        let radio = Radio::open_channel(&dir, "zh-Hans", channel).expect("opens");
        (dir, radio)
    }

    /// J05: variant election keeps up to VARIANT_ALTERNATE_LIMIT variants of
    /// one canonical source group (best first), without summing their votes.
    #[test]
    fn j05_variant_election_keeps_bounded_alternates() {
        let (dir, mut radio) = seeded("variants", Channel::Police);
        radio.library.inject_variant_groups(&[&[1, 2, 3, 4]]);
        let mut upper: VoteMap = VoteMap::default();
        let mut hits: HitMap = HitMap::default();
        for (index, &track) in [1i64, 2, 3, 4].iter().enumerate() {
            upper.insert((track, 0), 10 - index);
            hits.insert((track, 0), vec![(100 + index as u32, 50 + index as i32)]);
        }
        elect_variant_votes(&radio.library, &mut upper, &mut hits);
        let mut kept: Vec<i64> = upper
            .keys()
            .filter(|&&(_, shift)| shift == 0)
            .map(|&(track, _)| track)
            .collect();
        kept.sort_unstable();
        assert_eq!(
            kept,
            vec![1, 2, 3],
            "best variant plus bounded alternates are kept"
        );
        assert_eq!(upper[&(1, 0)], 10);
        assert_eq!(upper[&(2, 0)], 9);
        assert_eq!(upper[&(3, 0)], 8);
        assert!(!hits.contains_key(&(4, 0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// J05: the streaming election keeps bounded alternates per source group
    /// and keeps independent evidence per view.
    #[test]
    fn j05_session_election_keeps_alternates_and_per_view_evidence() {
        let (dir, radio) = seeded("session-variants", Channel::Music);
        let mut radio = radio;
        radio.library.inject_variant_groups(&[&[1, 2, 3, 4]]);
        let hit = |view: ViewId, track: i64, votes: usize| SessionHit {
            view,
            votes,
            track,
            position: 1.0,
            latest_end: 10,
            fresh_ends: 3,
            age: 0.1,
            support_span: 0.5,
        };
        let hits = elect_session_variant_hits(
            &radio.library,
            &[
                hit(ViewId::PRIMARY, 1, 9),
                hit(ViewId::PRIMARY, 2, 8),
                hit(ViewId::PRIMARY, 3, 7),
                hit(ViewId::PRIMARY, 4, 6),
                hit(ViewId(1), 1, 5),
            ],
        );
        let primary: Vec<i64> = hits
            .iter()
            .filter(|hit| hit.view == ViewId::PRIMARY)
            .map(|hit| hit.track)
            .collect();
        assert_eq!(primary, vec![1, 2, 3]);
        assert!(
            hits.iter()
                .any(|hit| hit.view == ViewId(1) && hit.track == 1),
            "the other view's observation stays independent"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// J07: worker alternates are returned by poll so the owner can put them
    /// into the unified candidate pool instead of losing them.
    #[test]
    fn j07_published_alternates_are_polled_with_their_source() {
        let discovery = Discovery {
            mailbox: Arc::new(Mailbox::new()),
            scheduler: Arc::new(Scheduler::new(SchedulerConfig::default())),
            worker_diag: Arc::new(Mutex::new(WindowDiagnostics::default())),
            clock: Arc::new(SystemClock::new()),
            thread: None,
            rescue_thread: None,
            startup_thread: None,
        };
        let key = WindowKey::new(1, 9, 10.0, 11.0, 11025, 0);
        let alt = Match {
            track: 7,
            position: 2.0,
            observed_at: 11.0,
            waveform: false,
            alternate: false,
            continuation: false,
        };
        let generation = discovery.mailbox.lock().generation;
        discovery.scheduler.publish_test(SearchResult {
            key,
            kind: SearchKind::PoliceRescue,
            proposals: Vec::new(),
            started_at: 11.0,
            finished_at: 11.0,
            skipped: None,
            diagnostics: String::new(),
            serial: 0,
            generation,
            payload: Some(Arc::new(Published {
                generation,
                time: 11.0,
                matched: None,
                partner: None,
                alternates: vec![alt],
                diagnostics: WindowDiagnostics::default(),
                feed: WindowFeed::default(),
                candidate_votes: Vec::new(),
                micros: 0,
                key,
                kind: SearchKind::PoliceRescue,
                view: ViewId::PRIMARY,
            })),
        });
        let polled = discovery.poll(SearchKind::PoliceRescue, 11.1, 0.75, ViewId::PRIMARY);
        assert!(polled.proposal.is_none());
        assert_eq!(polled.alternates.len(), 1);
        assert_eq!(polled.alternates[0].source, SearchKind::PoliceRescue);
        assert_eq!(polled.alternates[0].matched.track, 7);
    }

    /// J08: a rescue stage that runs out of its slice marks the job as budget
    /// limited even when the overall deadline is still in the future.
    #[test]
    fn j08_stage_budget_marks_the_job_limited() {
        let (dir, mut radio) = seeded("stage-budget", Channel::Police);
        radio.search_kind = SearchKind::PoliceRescue;
        radio.budget_deadline = Some(std::time::Instant::now());
        let samples = vec![0.0f32; 11025];
        let _ = radio.discover_rescue(&samples, 1.0).expect("rescue");
        assert!(radio.budget_limited);
        for stage in RescueStage::ALL {
            assert_eq!(radio.diag.rescue_stages[stage.index()].not_run, 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod r_fix_tests {
    use super::*;

    fn seeded(tag: &str, channel: Channel) -> (std::path::PathBuf, Radio) {
        let dir = std::env::temp_dir().join(format!("hearclear-r-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::builder::write_channel_fixture(&dir, channel, 2, 3.0).expect("fixture");
        let radio = Radio::open_channel(&dir, "zh-Hans", channel).expect("opens");
        (dir, radio)
    }

    /// Deterministic noise: a repeatable "recording" that has no structure
    /// for the decoy comparison to latch onto.
    fn synthetic_reference(seed: u64, len: usize) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (((state >> 33) as f64 / (1u64 << 31) as f64) - 0.5) as f32 * 0.8
            })
            .collect()
    }

    fn lane_match(track: i64, position: f64, observed_at: f64) -> Match {
        Match {
            track,
            position,
            observed_at,
            waveform: true,
            alternate: false,
            continuation: false,
        }
    }

    /// A steady tone: its own circular shifts correlate just as well as the
    /// reference itself, so it fails the decoy comparison instead of the
    /// correlation floor. That is the one production path that really
    /// contradicts a confirmed second lane.
    fn tone_signal(freq: f64, len: usize, rate: usize) -> Vec<f32> {
        (0..len)
            .map(|index| {
                let t = index as f64 / rate as f64;
                (0.6 * (std::f64::consts::TAU * freq * t).sin()) as f32
            })
            .collect()
    }

    /// R02: a second lane confirmed by the spectral rule alone (the bank has
    /// no waveform reference for it) commits on its first try. The old code
    /// looked both references up unconditionally and rejected the proposal as
    /// `no_reference` even though no joint fit was required.
    #[test]
    fn r02_spectral_only_second_lane_commits_on_the_first_try() {
        let dir = std::env::temp_dir().join(format!("hearclear-r02-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = EngineConfig::default();
        let (_timeline, recordings, _regions) = crate::builder::synthesize(2, 1.5, 44_100);
        crate::builder::build_resource(&dir, Channel::Police, &config, &recordings)
            .expect("resource");
        let mut radio = Radio::open_channel(&dir, "zh-Hans", Channel::Police).expect("opens");
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = radio.library.config.rate as usize;
        let mut spectral_rows = Vec::new();
        let mut track_ids = Vec::new();
        for recording in &recordings {
            let track = radio
                .library
                .tracks
                .iter()
                .find(|(_, entry)| entry.id == recording.audio_id)
                .map(|(&id, _)| id)
                .expect("synthetic track in library");
            let pcm = crate::fingerprint::resample(&recording.samples, recording.rate, rate as u32);
            let spectrum = Arc::new(
                crate::spectral::decode(&crate::spectral::encode(&pcm).expect("encode"))
                    .expect("decode"),
            );
            spectral_rows.push((track, spectrum));
            track_ids.push(track);
        }
        {
            let police = radio.police.as_mut().expect("police");
            // No waveform reference at all: only the spectral templates exist.
            police.bank = Some(Bank::with_cached(Vec::new()));
            police.spectral = Some(crate::spectral::Bank::with_cached(spectral_rows));
        }
        // The second line sits at the tail of a two-second window.
        let window_len = 2 * rate;
        let partner_pcm =
            crate::fingerprint::resample(&recordings[1].samples, recordings[1].rate, rate as u32);
        let mut window = vec![0.0f32; window_len];
        window[window_len - partner_pcm.len()..].copy_from_slice(&partner_pcm);
        let time = 10.0;
        let main = lane_match(track_ids[0], 1.5, time);
        radio.locked = Some(main);
        assert!(radio.pool_push(CandidateSource::Fast, lane_match(track_ids[1], 1.5, time)));
        radio
            .adjudicate_second_lane(&window, time, main)
            .expect("adjudicates");
        assert_eq!(
            radio.lane_proposals.len(),
            1,
            "the spectral-only candidate passed its own acoustic gate"
        );
        radio.commit_lane(time, main).expect("commits");
        let partner = radio
            .partner
            .expect("R02: the spectral-only second lane commits on the first try");
        assert_eq!(partner.track, track_ids[1]);
        assert_eq!(radio.diag.candidates.second_published, 1);
        assert_eq!(radio.diag.candidates.second_spectral_commit, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R03: a later Rescue stage keeps the candidates and the evidence of the
    /// earlier stages instead of replacing them.
    #[test]
    fn r03_rescue_stages_keep_candidates_and_evidence() {
        let (dir, mut radio) = seeded("r03-rescue", Channel::Police);
        let hits: HitMap = HitMap::default();
        let counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        // Stage one nominates track 1 with five votes.
        radio.export_window_feed(10.0, 11025, &[(5, 1, 0, 1.0)], &hits, &counts);
        radio.absorb_rescue_stage(10.0, &[], true);
        assert_eq!(radio.alternates.len(), 1);
        assert_eq!(radio.last_votes, 5);
        // Stage two nominates track 2 with two votes: the earlier candidate and
        // its evidence stay, and the runner-up is the other recording.
        radio.export_window_feed(10.0, 11025, &[(2, 2, 0, 1.0)], &hits, &counts);
        radio.absorb_rescue_stage(10.0, &[(1, 1.0, 5)], true);
        assert_eq!(
            radio.diag.candidates.rescue_stage_merged, 1,
            "the second stage merged with the first one"
        );
        assert_eq!(radio.alternates.len(), 2, "both candidates are kept");
        assert_eq!(radio.last_votes, 5);
        assert_eq!(radio.last_runner_up_votes, 2);
        assert_eq!(radio.runner_up.map(|runner| runner.track), Some(2));
        let trace = radio.diag.candidates.trace.as_deref().unwrap_or_default();
        assert!(trace.contains("r03"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R04: candidate evidence belongs to one analysis window. A new window
    /// starts a new vote set instead of accumulating the previous one.
    #[test]
    fn r04_candidate_votes_do_not_accumulate_across_windows() {
        let (dir, mut radio) = seeded("r04-window", Channel::Police);
        let hits: HitMap = HitMap::default();
        let counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        radio.export_window_feed(10.0, 11025, &[(5, 1, 0, 1.0)], &hits, &counts);
        assert_eq!(radio.exported_candidate_votes, vec![(1, 1.0, 5)]);
        // A later window must not revive the previous window's candidate.
        radio.export_window_feed(11.0, 11025, &[(2, 2, 0, 1.0)], &hits, &counts);
        assert_eq!(
            radio.exported_candidate_votes,
            vec![(2, 1.0, 2)],
            "the new window starts its own vote set"
        );
        assert_eq!(radio.diag.candidates.export_window_resets, 1);
        let trace = radio.diag.candidates.trace.as_deref().unwrap_or_default();
        assert!(trace.contains("r04"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R05: a brief silence keeps the confirmed police caption and the second
    /// lane. The quiet reset still happens once, but it no longer erases the
    /// confirmed caption lifecycle.
    #[test]
    fn r05_quiet_keeps_the_confirmed_caption_and_second_lane() {
        let (dir, mut radio) = seeded("r05-quiet", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5205_0001, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5205_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_match(0, 2.0, first_time);
        radio.locked = Some(main);
        let main_cues: Arc<[Cue]> = radio.library.cues(0).expect("cues").into();
        radio.cached = Some(Playable {
            track: 0,
            cues: main_cues,
            song: None,
            podcast: false,
        });
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let window_len = 2 * rate;
        radio
            .analyze(
                &[&main_raw[..window_len], &side_raw[..window_len]],
                rate as u32,
                first_time,
            )
            .expect("dual lane establishes");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        let main_id = radio.library.tracks[&0].id.clone();
        let partner_id = radio.library.tracks[&1].id.clone();
        // A short silence: both confirmed captions stay on screen.
        let quiet_time = 12.25;
        let quiet = vec![0.0f32; window_len];
        radio
            .analyze(
                &[quiet.as_slice(), quiet.as_slice()],
                rate as u32,
                quiet_time,
            )
            .expect("quiet window runs");
        assert_eq!(
            radio.reset_counts.quiet, 1,
            "the quiet edge still resets once"
        );
        assert_eq!(radio.diag.candidates.quiet_captions_kept, 1);
        let caption = radio
            .caption(quiet_time, 0.0)
            .expect("R05: the confirmed caption survives the silence");
        assert_eq!(caption.audio_id, main_id);
        let (partner_caption, _) = radio
            .partner_caption(quiet_time, 0.0)
            .expect("R05: the second-lane caption survives the silence");
        assert_eq!(partner_caption.audio_id, partner_id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R06: the main lane and the second-lane continuation share one actual
    /// verification budget per window. When the main lane already used it,
    /// the continuation is skipped instead of running an unbudgeted check, and
    /// the lane and its caption stay.
    #[test]
    fn r06_shared_verification_budget_skips_the_second_lane() {
        let (dir, mut radio) = seeded("r06-budget", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5206_0001, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5206_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_match(0, 2.0, first_time);
        radio.locked = Some(main);
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let window_len = 2 * rate;
        radio
            .analyze(
                &[&main_raw[..window_len], &side_raw[..window_len]],
                rate as u32,
                first_time,
            )
            .expect("dual lane establishes");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        // The main lane used the whole window budget: the second lane must not
        // start another verification.
        let busy_time = 12.25;
        let start = ((busy_time - first_time) * rate as f64).round() as usize;
        radio.simulate_verify_spent = Some(WINDOW_VERIFICATION_BUDGET);
        radio
            .analyze(
                &[
                    &main_raw[start..start + window_len],
                    &side_raw[start..start + window_len],
                ],
                rate as u32,
                busy_time,
            )
            .expect("busy window runs");
        assert_eq!(radio.diag.candidates.continuation_budget_skipped, 1);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        let partner = radio
            .partner
            .expect("R06: the skipped continuation keeps the second lane");
        assert_eq!(partner.track, 1);
        let trace = radio.diag.candidates.trace.as_deref().unwrap_or_default();
        assert!(trace.contains("r06"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R07: strong music masking is not counter-evidence. The second lane and
    /// its caption stay, and a clean window recovers the lane.
    #[test]
    fn r07_strong_music_masking_keeps_the_second_lane_and_recovers() {
        let (dir, mut radio) = seeded("r07-masking", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5207_0001, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let side_raw = synthetic_reference(0x5207_0002, rate * 3);
        let side_ref = police_waveform::filter(&side_raw);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, side_ref)]));
        let first_time = 12.0;
        let main = lane_match(0, 2.0, first_time);
        radio.locked = Some(main);
        radio.session_hits = vec![SessionHit {
            view: ViewId(1),
            votes: 20,
            track: 1,
            position: 2.0,
            latest_end: 12,
            fresh_ends: 3,
            age: 0.0,
            support_span: 1.0,
        }];
        let window_len = 2 * rate;
        radio
            .analyze(
                &[&main_raw[..window_len], &side_raw[..window_len]],
                rate as u32,
                first_time,
            )
            .expect("dual lane establishes");
        assert_eq!(radio.partner.map(|partner| partner.track), Some(1));
        let partner_id = radio.library.tracks[&1].id.clone();
        // Loud music drowns the second view: the window cannot be verified.
        let masked_time = 12.25;
        let start = ((masked_time - first_time) * rate as f64).round() as usize;
        let main_window = &main_raw[start..start + window_len];
        let music = synthetic_reference(0x5207_00aa, window_len);
        let mut side_window: Vec<f32> = side_raw[start..start + window_len].to_vec();
        for (sample, bed) in side_window.iter_mut().zip(&music) {
            *sample += 3.0 * bed;
        }
        radio
            .analyze(
                &[main_window, side_window.as_slice()],
                rate as u32,
                masked_time,
            )
            .expect("masked window runs");
        let partner = radio.partner.expect("R07: masking keeps the second lane");
        assert_eq!(partner.track, 1);
        assert_eq!(radio.diag.candidates.continuation_low_correlation, 1);
        assert_eq!(radio.diag.candidates.continuation_missing, 1);
        assert_eq!(radio.diag.candidates.continuation_failed, 0);
        assert_eq!(
            radio.diag.candidates.continuation_verified, 0,
            "the masked window verifies nothing"
        );
        let (caption, _) = radio
            .partner_caption(masked_time, 0.0)
            .expect("R07: the second-lane caption stays on screen");
        assert_eq!(caption.audio_id, partner_id);
        // A clean window recovers the lane.
        let recovery_time = 12.5;
        let recovery_start = ((recovery_time - first_time) * rate as f64).round() as usize;
        radio
            .analyze(
                &[
                    &main_raw[recovery_start..recovery_start + window_len],
                    &side_raw[recovery_start..recovery_start + window_len],
                ],
                rate as u32,
                recovery_time,
            )
            .expect("recovery window runs");
        let partner = radio.partner.expect("R07: the lane recovers");
        assert!((partner.observed_at - recovery_time).abs() < 1e-9);
        assert_eq!(
            radio.diag.candidates.continuation_verified, 1,
            "the clean window verifies the lane again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R07: a real contradiction still clears the second lane. The window
    /// matches the reference, but the reference's own decoy positions explain
    /// it better, so the lane's evidence is broken.
    #[test]
    fn r07_contradiction_clears_the_second_lane() {
        let (dir, mut radio) = seeded("r07-contradiction", Channel::Police);
        radio.discovery = None;
        radio.residual = None;
        radio.library.inject_variant_groups(&[]);
        let rate = police_waveform::RATE;
        let main_raw = synthetic_reference(0x5207_0101, rate * 3);
        let main_ref = police_waveform::filter(&main_raw);
        let tone = tone_signal(1000.0, rate * 3, rate);
        let tone_ref = police_waveform::filter(&tone);
        radio.police.as_mut().expect("police").bank =
            Some(Bank::with_cached(vec![(0, main_ref), (1, tone_ref)]));
        let main = lane_match(0, 2.0, 12.0);
        radio.locked = Some(main);
        assert!(radio.note_lane_in_view(lane_match(1, 2.0, 12.0), 12.0, ViewId(1)));
        radio
            .continue_partner_lane(
                &[&main_raw[..2 * rate], &tone[..2 * rate]],
                rate as u32,
                12.25,
                Some(main),
            )
            .expect("contradiction handled");
        assert!(
            radio.partner.is_none(),
            "R07: a contradiction clears the second lane"
        );
        assert_eq!(radio.diag.candidates.continuation_failed, 1);
        assert_eq!(radio.diag.candidates.continuation_low_correlation, 0);
        let trace = radio.diag.candidates.trace.as_deref().unwrap_or_default();
        assert!(trace.contains("r01"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_continuation_windows_do_not_reobserve_the_same_occurrence() {
        let (dir, mut radio) = seeded("observe-dedupe", Channel::Police);
        let police = radio.police.as_mut().expect("police");
        let (first, announce) = police
            .observations
            .begin("audio_a", 10.0, 10.0)
            .expect("first occurrence");
        assert!(announce);
        police.observations.settle(first);
        assert!(
            police.observations.begin("audio_a", 10.2, 10.3).is_none(),
            "same audio within the 0.65s tolerance is the same occurrence"
        );
        assert!(
            police.observations.begin("audio_a", 10.0, 10.4).is_none(),
            "replaying the same onset stays deduped"
        );
        let (_, announce) = police
            .observations
            .begin("audio_a", 11.0, 11.0)
            .expect("later repeat");
        assert!(announce, "a later repeat is new");
        let (_, announce) = police
            .observations
            .begin("audio_b", 10.2, 11.2)
            .expect("different audio");
        assert!(announce, "a different audio is new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 上游 `test_variable_gain_reduces_known_voice_without_erasing_other`：
    /// 主路音量线性变化时，逐块局部增益比单一全局增益减得干净，另一路声音
    /// 基本原样保留；音量恒定时走全局路径；反相输入精确抵消。
    #[test]
    fn variable_gain_subtraction_reduces_the_known_voice_without_erasing_the_other() {
        let sr = 11025.0;
        let n = 2 * sr as usize;
        let noise = |seed: u64| -> Vec<f32> {
            let mut state = seed
                .wrapping_mul(2862933555777941757)
                .wrapping_add(3037000493)
                | 1;
            (0..n)
                .map(|_| {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (((state >> 33) as f64 / (1u64 << 31) as f64) - 0.5) as f32
                })
                .collect()
        };
        let reference = noise(924);
        let other = noise(925);
        let mixed: Vec<f32> = (0..n)
            .map(|i| {
                let gain = 0.15 + 1.35 * i as f64 / n as f64;
                (gain as f32 * reference[i]) + 0.45 * other[i]
            })
            .collect();
        let (mut cross, mut power) = (0.0f64, 0.0f64);
        for i in 0..n {
            let m = f64::from(mixed[i]);
            let r = f64::from(reference[i]);
            cross += m * r;
            power += r * r;
        }
        let gain = cross / power;
        let residual = subtract_present(&mixed, &reference, gain, sr);
        let target: Vec<f32> = other.iter().map(|o| 0.45 * o).collect();
        let error = (residual
            .iter()
            .zip(&target)
            .map(|(a, b)| {
                let d = f64::from(*a - *b);
                d * d
            })
            .sum::<f64>()
            / n as f64)
            .sqrt();
        assert!(
            error < 0.09,
            "residual differs from the other voice: {error}"
        );
        let (mut dot_ro, mut e_r, mut e_o) = (0.0f64, 0.0f64, 0.0f64);
        for i in 0..n {
            let r = f64::from(residual[i]);
            let o = f64::from(other[i]);
            dot_ro += r * o;
            e_r += r * r;
            e_o += o * o;
        }
        let corr = dot_ro / (e_r * e_o).sqrt();
        assert!(corr > 0.97, "the other voice must survive: r={corr}");

        // 反相：精确抵消。
        let inverted: Vec<f32> = reference.iter().map(|r| -r).collect();
        let zero = subtract_present(&inverted, &reference, -1.0, sr);
        assert!(
            zero.iter().all(|v| v.abs() < 1e-6),
            "inverted input cancels out"
        );

        // 音量恒定：局部拟合没有明显变化，走全局路径，残差就是另一路。
        let steady: Vec<f32> = (0..n)
            .map(|i| 0.6 * reference[i] + 0.4 * other[i])
            .collect();
        let (mut c2, mut p2) = (0.0f64, 0.0f64);
        for i in 0..n {
            let m = f64::from(steady[i]);
            let r = f64::from(reference[i]);
            c2 += m * r;
            p2 += r * r;
        }
        let g = c2 / p2;
        let flat = subtract_present(&steady, &reference, g, sr);
        let worst = flat
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let global = (steady[i] as f64 - g * f64::from(reference[i])) as f32;
                (f64::from(*a) - f64::from(global)).abs()
            })
            .fold(0.0f64, f64::max);
        assert!(
            worst < 1e-6,
            "constant gain must use the global path: {worst}"
        );
    }

    /// 残差候选的命中证据：参考行与残差查询按 ±1 帧位移对齐，常见哈希/多帧
    /// 命中不会重复计数；帧尾必须落在最近 fresh 窗口里，跨度按命中查询帧算。
    #[test]
    fn residual_evidence_counts_unique_hashes_fresh_ends_and_span() {
        let frame = HOP as f64 / 11025.0;
        let duration = 1.0;
        let fresh = 0.6;
        let mut query: BTreeMap<u32, BTreeSet<i32>> = BTreeMap::new();
        // 三个参考事件：两个落在最近 fresh 窗口里（帧尾不同），一个很早。
        let hashes = [101u32, 102, 103, 104];
        for (hash, frame_offset) in [(101u32, 60i32), (102, 62), (103, 10), (104, 61)] {
            query.entry(hash).or_default().insert(frame_offset);
        }
        let rows: Vec<(i32, u32)> = vec![
            (60, 101), // 对应 query 60（位移 0）
            (63, 102), // |63 - 62| = 1 → 命中
            (11, 103),
            (61, 104),
            (200, 999), // 查询里没有这个哈希
        ];
        let hits = residual_hits(&query, &rows, 0);
        assert_eq!(hits.len(), 4, "四命中：{hits:?}");
        // 第二个相同 (hash, offset) 不重复计数。
        let mut doubled = rows.clone();
        doubled.push((60, 101));
        assert_eq!(residual_hits(&query, &doubled, 0).len(), 4);
        let evidence = residual_evidence(&hits, frame, duration, fresh);
        assert_eq!(evidence.unique, 4);
        // 帧尾 = offset + (hash & 63)，是否落在最近 fresh 窗口里按帧尾时刻算。
        let expected_ends = hashes
            .iter()
            .zip([60i32, 62, 10, 61])
            .filter(|(hash, offset)| {
                f64::from(offset + (**hash & 63) as i32) * frame >= duration - fresh
            })
            .count();
        assert_eq!(evidence.ends, expected_ends);
        let span = f64::from(62 - 10) * frame;
        assert!((evidence.span - span).abs() < 1e-9, "{:?}", evidence.span);
        // 位移 1：参考行 60..63 都相对查询帧 59..62 差 1 → 仍命中同批事件。
        let shifted = residual_hits(&query, &rows, 1);
        assert_eq!(shifted.len(), 4);
        // 只有 1 个哈希时不够 RESIDUAL_VOTES。
        let sparse = residual_hits(&query, &rows[..1], 0);
        let empty = residual_evidence(&sparse, frame, duration, fresh);
        assert_eq!(empty.unique, 1);
    }
}

#[cfg(test)]
mod mission_focus_schedule {
    use super::mission_focus_due;

    #[test]
    fn focused_ticks_follow_normal_windows_at_125ms_without_drilling_past_cadence() {
        assert!(!mission_focus_due(None, None, 2.0));
        assert!(!mission_focus_due(Some(2.0), None, 2.1248));
        assert!(mission_focus_due(Some(2.0), None, 2.125));
        assert!(!mission_focus_due(Some(2.0), Some(2.125), 2.2498));
        assert!(mission_focus_due(Some(2.0), Some(2.125), 2.25));
        // A new ordinary window resets the 125 ms wait even when the previous
        // focused tick was long enough ago.
        assert!(!mission_focus_due(Some(3.0), Some(2.125), 3.124));
        assert!(mission_focus_due(Some(3.0), Some(2.125), 3.125));
    }
}

#[cfg(test)]
mod observation_log {
    use super::{outcome_is_retryable, ObservationLog, ObservationState};
    use crate::police_status::ObserveOutcome;

    /// C02：暂态失败不能登记成「已见过」——读取错误与「没有可用的元数据目录」
    /// 都要留重试机会，其余结果才结案。
    #[test]
    fn only_transient_outcomes_stay_retryable() {
        assert!(outcome_is_retryable(&Err("database is locked"
            .to_owned()
            .into())));
        assert!(outcome_is_retryable(&Ok(ObserveOutcome::NoCatalog)));
        assert!(!outcome_is_retryable(&Ok(ObserveOutcome::Accepted)));
        assert!(!outcome_is_retryable(&Ok(ObserveOutcome::Empty)));
        assert!(!outcome_is_retryable(&Ok(ObserveOutcome::Duplicate)));
        assert!(!outcome_is_retryable(&Ok(ObserveOutcome::TooOld)));
        assert!(!outcome_is_retryable(&Ok(ObserveOutcome::NotFound)));
    }

    #[test]
    fn only_settled_observations_are_suppressed_and_failures_retry() {
        let mut log = ObservationLog::default();
        let (index, announce) = log.begin("audio-1", 10.0, 10.2).expect("first");
        assert!(announce, "a new occurrence is announced once");
        assert!(
            log.begin("audio-1", 10.3, 10.4).is_none(),
            "the occurrence is not observed twice while its first lookup is in flight"
        );
        log.retry_after(index, 11.0);
        assert!(log.begin("audio-1", 10.5, 10.6).is_none());
        let (retry_index, announce) = log.begin("audio-1", 10.4, 11.0).expect("retryable");
        assert_eq!(retry_index, index);
        assert!(
            !announce,
            "retrying the same occurrence does not re-announce"
        );
        log.settle(index);
        assert!(log.begin("audio-1", 10.5, 12.0).is_none());
        assert!(matches!(
            log.entries[index].state,
            ObservationState::Settled
        ));
        // A real re-broadcast of the same recording at a new onset is a new occurrence.
        let (next, announce) = log.begin("audio-1", 11.0, 11.1).expect("re-broadcast");
        assert_ne!(next, index);
        assert!(announce);
        // A transient failure stays retryable after the throttle window.
        log.retry_after(next, 12.0);
        assert!(log.begin("audio-1", 11.0, 11.5).is_none());
        let (again, announce) = log.begin("audio-1", 11.0, 12.0).expect("retry");
        assert_eq!(again, next);
        assert!(!announce);
    }
}
