//! 可选的游戏音频身份探针（只读）。
//!
//! 通过 ViceHook 的 `patternFind` / `memRead` 在游戏 1.0.2.1 的映像里定位电台管理器、
//! 时钟、声音池和活动语音池，轮询当前电台/音乐槽位与语音音效的身份（entry hash、
//! stream id、wave / container）和播放位置，写进全局快照，由各频道在下一包音频前取用。
//! 不注入、不改内存、不调用游戏函数；锚点对不上或接口缺失时只记日志，频道照常走指纹。

use std::{
    ffi::{c_void, CString},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use crate::game_identity::{GameAudioSnapshot, GameRadioState, GameSpeech};

use super::game_data::MemoryApi;

const GAME_FLOOR: usize = 0x1_0000_0000;
const MAX_RADIO_SECONDS: f64 = 3.0 * 60.0 * 60.0;
/// 探针轮询间隔：默认 125 ms，可用环境变量 `HEARCLEAR_PROBE_MS` 覆盖（100–500）。
fn poll_interval() -> Duration {
    static INTERVAL: OnceLock<Duration> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let ms = std::env::var("HEARCLEAR_PROBE_MS")
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .map(|ms| ms.clamp(100, 500))
            .unwrap_or(125);
        Duration::from_millis(ms)
    })
}
/// 电台槽位的位置连续这么多拍（125 ms 一拍，约 1.5 秒）没变，就当作时钟卡住、
/// 不在播（参考实现同样的时长）。
const RADIO_CLOCK_STALL_POLLS: u32 = 12;

const PAT_IS_RADIO_RETUNING_INNER: &str =
    "48 83 EC 28 48 8B 0D ? ? ? ? E8 ? ? ? ? 48 85 C0 74 0C 83 B8 ? ? ? ? 03";
const PAT_GET_PLAYER_RADIO_IDX_INNER: &str =
    "48 83 EC 28 48 8B 0D ? ? ? ? E8 ? ? ? ? 48 85 C0 74 13 48 8B 0D ? ? ? ?";
const PAT_AUDIO_IS_MUSIC_PLAYING_HASH: &str =
    "48 B9 C5 03 A0 7B C1 05 11 B0 48 89 08 EB C2";
const PAT_RADIO_CLOCK_MGR: &str = "B8 60 16 00 00 48 03 05 ? ? ? ? C3";
const PAT_SOUND_POOL_BUCKETS: &str =
    "4C 8B 0D ? ? ? ? 4D 85 C9 74 D3 41 F6 C0 10 75 2B 4C 69 C2 D0 8A 00 00";
const PAT_SPEECH_SOUND: &str =
    "48 8D 05 ? ? ? ? 48 8D 8E 26 01 00 00 48 89 06 C7 86 08 01 00 00 FF FF FF FF";
const PAT_SCANNER_SPEECH_PHRASE: &str =
    "48 8D 05 ? ? ? ? 48 8D 8E 60 02 00 00 48 89 06 E8 ? ? ? ? 48 89 F0 48 83 C4 20 5E C3";
const PAT_ACTIVE_SPEECH_POOL: &str =
    "48 8B 05 ? ? ? ? 83 78 0C 00 0F 84 ? ? ? ? C5 FA 10 35";
const PAT_CANCEL_ALL_POLICE_REPORTS_HASH: &str =
    "48 B9 50 F0 06 4B 90 4E 8F 89 48 89 08 EB CD";
const PAT_RESOLVE_PED_HANDLE: &str =
    "56 48 83 EC 20 E8 ? ? ? ? 48 85 C0 74 1E 48 89 C6 48 8B 00 BA 59 16 82 94 48 89 F1";
/// `GET_PED_WANTED_LEVEL`（引擎函数，不是脚本 native；与上游 LeonidaSub 相同的特征）。
const PAT_GET_PED_WANTED_LEVEL: &str =
    "56 57 48 83 EC 28 E8 ? ? ? ? 31 F6 48 85 C0 74 1B 8B 88 ? ? ? ?";
const PAT_GET_LAST_PLAYED_SPEECH_INNER: &str =
    "56 48 83 EC 20 31 F6 48 85 C9 74 27 8B 89 ? ? ? ? E8 ? ? ? ? 48 85 C0 74 17 8B 80 ? ? ? ?";
// 警频接收器（0 星 Auto 模式可听性判定）的 6 个锚点来源特征，与 LeonidaSub
// `anchors.rs` 相同（同为 1.0.2.1 构建）。
const PAT_SCANNER_SUBMIXES: &str = "48 8B 05 ? ? ? ? 48 89 F2 48 8B 48 18 E8 ? ? ? ? 66 89 05 ? ? ? ? 48 89 F1 41 B0 01 41 B1 01 66 44 89 74 24 28 66 44 89 74 24 20 0F BF 15 ? ? ? ? E8 ? ? ? ?";
const PAT_SUBMIX_REFCOUNT: &str = "48 8B 05 ? ? ? ? 48 69 CB 20 08 00 00 48 8B 40 18 FF 84 08 E0 07 00 00";
const PAT_SCANNER_PED_POOL: &str = "41 B8 64 7A 68 9D 41 B9 01 00 00 00 48 8B 48 08 8B 50 10 E8 ? ? ? ? 48 89 F1 89 C2 41 B8 A8 00 00 00 48 C7 46 20 00 00 00 00 E8 ? ? ? ? 48 8B 4C 24 28 48 89 35 ? ? ? ?";
const PAT_SCANNER_VEHICLE_POOL: &str = "41 B8 B6 F9 0C E2 41 B9 01 00 00 00 48 8B 48 08 8B 50 10 E8 ? ? ? ? 48 89 F1 89 C2 41 B8 A8 00 00 00 48 C7 46 20 00 00 00 00 E8 ? ? ? ? 48 8B 4C 24 28 48 89 35 ? ? ? ?";
const PAT_PED_VEHICLE: &str = "8B 8F 9C 00 00 00 E8 ? ? ? ? 48 85 C0 74 40 48 8B 88 98 08 00 00 48 85 C9 74 34 F6 40 10 20 74 2E 8B 89 9C 00 00 00 E8 ? ? ? ? 48 85 C0 74 1E";
const PAT_SCANNER_LISTENERS: &str = "80 F9 02 73 17 0F B6 C1 48 8D 0D ? ? ? ? 48 69 C0 B0 10 00 00 48 8D 44 08 30 C3";
// 原生剧情字幕管理器（v1.2.0 动态避让用）：init 里 +0x1F 的 RIP 引用、shutdown 里 +5 的 RIP 引用。
const PAT_SUBTITLE_MGR_INIT: &str = "56 48 83 EC 20 B9 F0 09 00 00 E8 ? ? ? ? 48 89 C6 48 85 C0 74 08 48 89 F1 E8 ? ? ? ? 48 89 35 ? ? ? ?";
const PAT_SUBTITLE_MGR_SHUTDOWN: &str = "56 48 83 EC 20 48 8B 35 ? ? ? ? 48 85 F6 74 20 48 89 F1 E8 ? ? ? ? BA F0 09 00 00 48 89 F1";

static SNAPSHOT: OnceLock<Mutex<Arc<GameAudioSnapshot>>> = OnceLock::new();
/// 游戏状态是否该挂起字幕（pause/loading/cutscene/dead），以及是否硬挂起。
static GAME_SUSPENDED: AtomicBool = AtomicBool::new(false);
static GAME_SUSPENDED_HARD: AtomicBool = AtomicBool::new(false);
/// 原生剧情字幕当前在屏行数（0–4），overlay 做动态避让用。
static NATIVE_SUBTITLES: AtomicU8 = AtomicU8::new(0);

/// 游戏状态挂起：`(suspended, hard)`。
pub(super) fn game_suspended() -> (bool, bool) {
    (
        GAME_SUSPENDED.load(Ordering::Relaxed),
        GAME_SUSPENDED_HARD.load(Ordering::Relaxed),
    )
}

/// 原生剧情字幕在屏行数（0–4）。
pub(super) fn native_subtitles() -> u8 {
    NATIVE_SUBTITLES.load(Ordering::Relaxed)
}

/// 最近一次探针结果；探针没启动或没更新时 `fresh()` 为假，频道会退回指纹。
///
/// 返回 `Arc`：每个频道线程每个音频包（约 25 ms）都要取一次快照，整份 clone
/// （最多 8 条语音 + 48 条 sound 的 Vec）太浪费；换 Arc 只加一次引用计数。
pub(super) fn snapshot() -> Arc<GameAudioSnapshot> {
    SNAPSHOT
        .get()
        .and_then(|slot| slot.lock().ok().map(|guard| Arc::clone(&guard)))
        .unwrap_or_default()
}

fn publish(next: GameAudioSnapshot) {
    let slot = SNAPSHOT.get_or_init(|| Mutex::new(Arc::new(GameAudioSnapshot::default())));
    if let Ok(mut guard) = slot.lock() {
        *guard = Arc::new(next);
    }
}

#[derive(Default, Clone, Debug)]
struct Anchors {
    g_radio_manager_slot: Option<usize>,
    g_radio_clock_mgr_slot: Option<usize>,
    g_sound_pool_buckets_slot: Option<usize>,
    g_sound_slot_stride: Option<usize>,
    vt_speech_sound: Option<usize>,
    vt_scanner_speech_phrase: Option<usize>,
    g_active_speech_pool_slot: Option<usize>,
    fn_get_player_radio_entity: Option<usize>,
    g_police_scanner: Option<usize>,
    fn_resolve_ped_handle: Option<usize>,
    fn_get_speech_audio_entity: Option<usize>,
    /// 引擎侧通缉星级（参考实现 `scanner_player` 用它比脚本 native 更早看到星级）。
    fn_get_ped_wanted_level: Option<usize>,
    /// 通缉对象（带星级的对象）读取函数与对象里的星级字段偏移。
    fn_get_ped_wanted_object: Option<usize>,
    wanted_level_offset: Option<usize>,
    /// 警频接收器（0 星 Auto 模式可听性判定）：ScannerFE / ScannerPos 绑定计数。
    g_scanner_fe: Option<usize>,
    g_scanner_pos: Option<usize>,
    /// 警频行人 / 车辆接收器池指针槽。
    g_scanner_ped_pool_slot: Option<usize>,
    g_scanner_vehicle_pool_slot: Option<usize>,
    /// `PedComponents` 表起址（步长槽 +0x0、索引槽 +0xC、池槽 +0x1C）。
    g_ped_components: Option<usize>,
    /// 两组监听点表起址（`0xAB73C10`）。
    g_scanner_listeners: Option<usize>,
    /// 原生剧情字幕管理器指针槽（读在屏行数做避让）。
    g_subtitle_manager_slot: Option<usize>,
    has_radio: bool,
    has_speech: bool,
}

impl Anchors {
    /// 警频接收器判定需要的 6 个锚点是否齐全。
    fn scanner_receiver_ready(&self) -> bool {
        self.g_scanner_fe.is_some()
            && self.g_scanner_pos.is_some()
            && self.g_scanner_ped_pool_slot.is_some()
            && self.g_scanner_vehicle_pool_slot.is_some()
            && self.g_ped_components.is_some()
            && self.g_scanner_listeners.is_some()
    }
}

/// 探针线程的可读区缓存（对应 LeonidaSub 的 readable-region cache 简化版：
/// ViceHook 没有 VirtualQuery，所以成功/失败都用一次真实 memRead 换一段 TTL）。
/// 声音池、语音池、警频接收器池这些反复探测的大块地址不再每拍重读。
const READABLE_CACHE_SLOTS: usize = 64;
const READABLE_NEGATIVE_PAGES: usize = 64;
const READABLE_POSITIVE_TTL: Duration = Duration::from_secs(30);
const READABLE_NEGATIVE_TTL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default)]
struct ReadableRegion {
    base: usize,
    limit: usize,
    expires: Option<Instant>,
}

#[derive(Clone, Copy, Default)]
struct ReadableNegPage {
    page: usize,
    expires: Option<Instant>,
}

struct ReadableCache {
    positive: [ReadableRegion; READABLE_CACHE_SLOTS],
    next_positive: usize,
    negative: [ReadableNegPage; READABLE_NEGATIVE_PAGES],
}

impl Default for ReadableCache {
    fn default() -> Self {
        Self {
            positive: [ReadableRegion::default(); READABLE_CACHE_SLOTS],
            next_positive: 0,
            negative: [ReadableNegPage::default(); READABLE_NEGATIVE_PAGES],
        }
    }
}

impl ReadableCache {
    fn neg_index(page: usize) -> usize {
        ((page >> 12) ^ (page >> 20)) & (READABLE_NEGATIVE_PAGES - 1)
    }

    fn lookup(&mut self, addr: usize, end: usize, now: Instant) -> Option<bool> {
        for region in &mut self.positive {
            if region.base != 0 && addr >= region.base && end <= region.limit {
                if region.expires.is_some_and(|expires| now < expires) {
                    return Some(true);
                }
                *region = ReadableRegion::default();
            }
        }
        let first = addr & !0xFFF;
        let last = (end - 1) & !0xFFF;
        let pages = ((last - first) >> 12) + 1;
        if pages <= READABLE_NEGATIVE_PAGES as usize {
            let mut page = first;
            loop {
                let index = Self::neg_index(page);
                let entry = self.negative[index];
                if entry.page == page {
                    if entry.expires.is_some_and(|expires| now < expires) {
                        return Some(false);
                    }
                    self.negative[index] = ReadableNegPage::default();
                }
                if page == last {
                    break;
                }
                page += 0x1000;
            }
        }
        None
    }

    fn insert_positive(&mut self, addr: usize, end: usize, now: Instant) {
        self.positive[self.next_positive] = ReadableRegion {
            base: addr,
            limit: end,
            expires: Some(now + READABLE_POSITIVE_TTL),
        };
        self.next_positive = (self.next_positive + 1) % READABLE_CACHE_SLOTS;
    }

    fn insert_negative(&mut self, addr: usize, now: Instant) {
        let page = addr & !0xFFF;
        self.negative[Self::neg_index(page)] = ReadableNegPage {
            page,
            expires: Some(now + READABLE_NEGATIVE_TTL),
        };
    }
}

thread_local! {
    static READABLE_CACHE: std::cell::RefCell<ReadableCache> =
        std::cell::RefCell::new(ReadableCache::default());
}

struct Mem {
    api: MemoryApi,
}

impl Mem {
    fn read(&self, addr: usize, out: &mut [u8]) -> bool {
        addr >= GAME_FLOOR
            && !out.is_empty()
            && unsafe {
                (self.api.mem_read)(
                    addr as *const c_void,
                    out.as_mut_ptr().cast(),
                    out.len(),
                )
            } != 0
    }

    fn copy<T: Copy>(&self, addr: usize) -> Option<T> {
        let mut value = std::mem::MaybeUninit::<T>::uninit();
        // SAFETY: `bytes` covers exactly one `T`; `read` either fills all of it or
        // the value is never assumed initialized.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(value.as_mut_ptr().cast::<u8>(), std::mem::size_of::<T>())
        };
        if !self.read(addr, bytes) {
            return None;
        }
        Some(unsafe { value.assume_init() })
    }

    fn readable(&self, addr: usize, len: usize) -> bool {
        if len == 0 || len > 0x40_0000 || addr < GAME_FLOOR {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        let now = Instant::now();
        let cached = READABLE_CACHE.with(|cache| cache.borrow_mut().lookup(addr, end, now));
        if let Some(hit) = cached {
            return hit;
        }
        // 用栈上的固定缓冲分块探测，不做堆分配：探针每 250 ms 对语音句柄
        // （0.7/2.6 KB）、活动语音池（几十 KB）和电台槽位反复调用 readable，
        // 以前每次都分配一块临时 Vec。4 KB 以内仍是一次 mem_read，和原来一样。
        let mut probe = [0u8; 4096];
        let mut offset = 0usize;
        while offset < len {
            let Some(at) = addr.checked_add(offset) else {
                return false;
            };
            let chunk = (len - offset).min(probe.len());
            if !self.read(at, &mut probe[..chunk]) {
                READABLE_CACHE.with(|cache| cache.borrow_mut().insert_negative(at, now));
                return false;
            }
            offset += chunk;
        }
        READABLE_CACHE.with(|cache| cache.borrow_mut().insert_positive(addr, end, now));
        true
    }

    fn ptr(&self, addr: usize) -> Option<usize> {
        self.copy::<usize>(addr)
    }

    fn u8(&self, addr: usize) -> Option<u8> {
        self.copy::<u8>(addr)
    }

    fn u16(&self, addr: usize) -> Option<u16> {
        self.copy::<u16>(addr)
    }

    fn u32(&self, addr: usize) -> Option<u32> {
        self.copy::<u32>(addr)
    }

    fn u64(&self, addr: usize) -> Option<u64> {
        self.copy::<u64>(addr)
    }

    fn i32(&self, addr: usize) -> Option<i32> {
        self.copy::<i32>(addr)
    }

    fn f64(&self, addr: usize) -> Option<f64> {
        self.copy::<f64>(addr)
    }
}

/// 解析一行 IDA 风格特征码（`48 8B 05 ? ? ? ? C3`，`?` / `??` 为通配）。
fn parse_pattern(pattern: &str) -> Option<Vec<Option<u8>>> {
    let mut out = Vec::new();
    for token in pattern.split_whitespace() {
        if token == "?" || token == "??" {
            out.push(None);
        } else {
            out.push(Some(u8::from_str_radix(token, 16).ok()?));
        }
    }
    (!out.is_empty()).then_some(out)
}

fn read_mem(api: &MemoryApi, addr: usize, out: &mut [u8]) -> bool {
    !out.is_empty()
        && addr >= GAME_FLOOR
        && unsafe {
            (api.mem_read)(
                addr as *const c_void,
                out.as_mut_ptr().cast(),
                out.len(),
            )
        } != 0
}

/// 从内存里的 PE 头找 `.text` 段（可执行代码段）的起点与虚拟大小。
fn text_range(api: &MemoryApi) -> Option<(usize, usize)> {
    let base = api.game_base;
    let mut dos = [0u8; 0x40];
    if !read_mem(api, base, &mut dos) {
        return None;
    }
    let pe = u32::from_le_bytes(dos[0x3c..0x40].try_into().ok()?) as usize;
    let mut nt = [0u8; 0x18];
    if !read_mem(api, base.checked_add(pe)?, &mut nt) {
        return None;
    }
    let sections = (u16::from_le_bytes(nt[6..8].try_into().ok()?) as usize).min(64);
    let optional = u16::from_le_bytes(nt[20..22].try_into().ok()?) as usize;
    let table = base.checked_add(pe)?.checked_add(24 + optional)?;
    let mut headers = vec![0u8; sections * 40];
    if !read_mem(api, table, &mut headers) {
        return None;
    }
    for index in 0..sections {
        let header = &headers[index * 40..index * 40 + 40];
        let virtual_size = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
        let virtual_address = u32::from_le_bytes(header[12..16].try_into().ok()?) as usize;
        let characteristics = u32::from_le_bytes(header[36..40].try_into().ok()?);
        if header.starts_with(b".text") && characteristics & 0x2000_0000 != 0 && virtual_size > 0 {
            return Some((base.checked_add(virtual_address)?, virtual_size));
        }
    }
    None
}

/// 自己用 `memRead` 扫 `.text`：和 LeonidaSub 的 `find_pattern` 一样取第一个匹配。
///
/// 不走 ViceHook 的 `patternFind`，是因为它要求「恰好唯一匹配」才给地址，
/// 且它和 ViceHook 的初始化存在时序关系；自己读段再扫一遍最稳。
fn scan_text(api: &MemoryApi, pattern: &str) -> Option<(usize, usize)> {
    let pat = parse_pattern(pattern)?;
    let (start, length) = text_range(api)?;
    let width = pat.len();
    let anchor_index = pat.iter().position(|byte| byte.is_some())?;
    let anchor = pat[anchor_index]?;
    const CHUNK: usize = 8 << 20;
    let mut buffer = vec![0u8; CHUNK + width];
    let mut first = None;
    let mut count = 0usize;
    let mut offset = 0usize;
    while offset + width <= length {
        let take = CHUNK.min(length - offset);
        // 多读 width-1 字节，跨块边界的匹配也能看到完整特征码。
        let read_len = (take + width - 1).min(length - offset);
        if !read_mem(api, start + offset, &mut buffer[..read_len]) {
            return first.map(|addr| (addr, count));
        }
        let haystack = &buffer[..read_len];
        let mut base = 0usize;
        loop {
            let mut from = base + anchor_index;
            let mut found = None;
            while from + (width - anchor_index) <= haystack.len() {
                let Some(step) = haystack[from..].iter().position(|&byte| byte == anchor) else {
                    break;
                };
                let index = from + step;
                let Some(candidate) = index.checked_sub(anchor_index) else {
                    from = index + 1;
                    continue;
                };
                if candidate + width > read_len {
                    break;
                }
                let matches = pat.iter().enumerate().all(|(k, want)| {
                    want.is_none_or(|value| haystack[candidate + k] == value)
                });
                if matches {
                    found = Some(candidate);
                    break;
                }
                from = index + 1;
            }
            let Some(candidate) = found else {
                break;
            };
            // 落在下一块里的匹配留给下一块，避免重复计数。
            if candidate >= take {
                break;
            }
            if first.is_none() {
                first = Some(start + offset + candidate);
            }
            count += 1;
            base = candidate + 1;
        }
        offset += take;
    }
    first.map(|addr| (addr, count))
}

fn pattern_address(api: &MemoryApi, pattern: &str) -> Option<usize> {
    // 先走 ViceHook 的 patternFind（要求恰好唯一匹配）；拿不到就用自己扫 .text
    // 的结果（取第一个匹配，和 LeonidaSub 一致），不把探针绑死在它的行为上。
    if let Ok(c) = CString::new(pattern) {
        let mut count = 0i32;
        let address = unsafe { (api.pattern_find)(c.as_ptr(), &mut count) } as usize;
        if address != 0 && count == 1 {
            return Some(address);
        }
    }
    let (address, count) = scan_text(api, pattern)?;
    crate::trace::debug(
        "game.pattern",
        serde_json::json!({
            "channel": "police",
            "pattern": &pattern[..pattern.len().min(48)],
            "matches": count,
            "rva": address.saturating_sub(api.game_base),
        }),
    );
    Some(address)
}

fn resolve_rip(mem: &Mem, instr: usize, disp_offset: usize, instr_len: usize) -> Option<usize> {
    let displacement = mem.i32(instr.checked_add(disp_offset)?)?;
    let next = instr.checked_add(instr_len)? as isize;
    next.checked_add(displacement as isize).map(|value| value as usize)
}

/// 上游 `derive_wanted_object_fallback`：从 `GET_PED_WANTED_LEVEL` 的机器码里读出
/// 它调用的「取通缉对象」函数（`call rel32`）和对象里星级字段的偏移
/// （`mov esi, [rax+off]`）。读不出来就只留星级函数。
fn derive_wanted_object(mem: &Mem, addr: usize) -> Option<(usize, usize)> {
    let mut bytes = [0u8; 0x2D];
    if !mem.read(addr, &mut bytes) {
        return None;
    }
    if bytes[0x06] != 0xE8 || bytes[0x27..0x29] != [0x8B, 0xB7] {
        return None;
    }
    let object = resolve_rip(mem, addr + 0x06, 1, 5)?;
    let end = mem.api.game_base.checked_add(mem.api.image_size)?;
    if object < mem.api.game_base || object >= end {
        return None;
    }
    let offset = u32::from_le_bytes(bytes[0x29..0x2D].try_into().ok()?) as usize;
    (offset != 0 && offset <= 0x20000).then_some((object, offset))
}

fn resolve_anchors(api: MemoryApi) -> Anchors {
    let mem = Mem { api };
    let mut anchors = Anchors::default();
    let raws = |pattern: &str| pattern_address(&api, pattern);

    if let Some(addr) = raws(PAT_IS_RADIO_RETUNING_INNER) {
        anchors.g_radio_manager_slot = resolve_rip(&mem, addr + 4, 3, 7);
        anchors.fn_get_player_radio_entity = resolve_rip(&mem, addr + 11, 1, 5);
    }
    if anchors.g_radio_manager_slot.is_none() {
        if let Some(addr) = raws(PAT_GET_PLAYER_RADIO_IDX_INNER) {
            anchors.g_radio_manager_slot = resolve_rip(&mem, addr + 4, 3, 7);
        }
    }
    if let Some(addr) = raws(PAT_RADIO_CLOCK_MGR) {
        anchors.g_radio_clock_mgr_slot = resolve_rip(&mem, addr + 5, 3, 7);
    }
    if let Some(addr) = raws(PAT_SOUND_POOL_BUCKETS) {
        anchors.g_sound_pool_buckets_slot = resolve_rip(&mem, addr, 3, 7);
        anchors.g_sound_slot_stride = resolve_rip(&mem, addr + 0x2D, 3, 7);
    }
    let rip_target = |pattern: &str| {
        let addr = pattern_address(&api, pattern)?;
        let target = resolve_rip(&mem, addr, 3, 7)?;
        let end = api.game_base.checked_add(api.image_size)?;
        (target >= api.game_base && target < end).then_some(target)
    };
    anchors.vt_speech_sound = rip_target(PAT_SPEECH_SOUND);
    anchors.vt_scanner_speech_phrase = rip_target(PAT_SCANNER_SPEECH_PHRASE);
    anchors.g_active_speech_pool_slot = rip_target(PAT_ACTIVE_SPEECH_POOL);
    if let Some(addr) = raws(PAT_CANCEL_ALL_POLICE_REPORTS_HASH) {
        if addr >= api.game_base.saturating_add(0x15) {
            if let Some(inner) = resolve_rip(&mem, addr - 0x15, 1, 5) {
                anchors.g_police_scanner = resolve_rip(&mem, inner, 3, 7);
            }
        }
    }
    anchors.fn_resolve_ped_handle = raws(PAT_RESOLVE_PED_HANDLE);
    if let Some(addr) = raws(PAT_GET_LAST_PLAYED_SPEECH_INNER) {
        anchors.fn_get_speech_audio_entity = resolve_rip(&mem, addr + 0x12, 1, 5);
    }
    if let Some(addr) = raws(PAT_GET_PED_WANTED_LEVEL) {
        anchors.fn_get_ped_wanted_level = Some(addr);
        if let Some((object, offset)) = derive_wanted_object(&mem, addr) {
            anchors.fn_get_ped_wanted_object = Some(object);
            anchors.wanted_level_offset = Some(offset);
        }
    }
    // ---- 警频接收器锚点（参考 LeonidaSub anchors.rs / docs/m0-offsets.md）----
    // `SCANNER_SUBMIXES` 初始化 ScannerFE / ScannerPos 两个子混音索引，并引用
    // 电台时钟管理器作为混音器的同一指针槽；`SUBMIX_REFCOUNT` 的引用也必须
    // 指向同一个槽，三者对上才收。
    let submixes = || {
        let init = pattern_address(&api, PAT_SCANNER_SUBMIXES)?;
        let manager = anchors.g_radio_clock_mgr_slot?;
        if resolve_rip(&mem, init, 3, 7)? != manager
            || rip_target(PAT_SUBMIX_REFCOUNT)? != manager
        {
            return None;
        }
        let fe = resolve_rip(&mem, init + 0x13, 3, 7)?;
        let pos = resolve_rip(&mem, init + 0x2f, 3, 7)?;
        let end = api.game_base.checked_add(api.image_size)?;
        (fe != pos
            && fe >= api.game_base
            && pos >= api.game_base
            && fe % 2 == 0
            && pos % 2 == 0
            && fe <= end.saturating_sub(2)
            && pos <= end.saturating_sub(2))
        .then_some((fe, pos))
    };
    if let Some((fe, pos)) = submixes() {
        anchors.g_scanner_fe = Some(fe);
        anchors.g_scanner_pos = Some(pos);
    }
    let emitter_pool = |pattern: &str| {
        let site = pattern_address(&api, pattern)?;
        let slot = resolve_rip(&mem, site + 0x35, 3, 7)?;
        let end = api.game_base.checked_add(api.image_size)?;
        (slot >= api.game_base && slot % 8 == 0 && slot.checked_add(8)? <= end).then_some(slot)
    };
    anchors.g_scanner_ped_pool_slot = emitter_pool(PAT_SCANNER_PED_POOL);
    anchors.g_scanner_vehicle_pool_slot = emitter_pool(PAT_SCANNER_VEHICLE_POOL);
    anchors.g_scanner_listeners = (|| {
        let site = pattern_address(&api, PAT_SCANNER_LISTENERS)?;
        let table = resolve_rip(&mem, site + 8, 3, 7)?;
        let end = api.game_base.checked_add(api.image_size)?;
        (table >= api.game_base && table.checked_add(0x30 + 2 * 0x10b0)? <= end).then_some(table)
    })();
    anchors.g_ped_components = (|| {
        let caller = pattern_address(&api, PAT_PED_VEHICLE)?;
        let site = resolve_rip(&mem, caller + 6, 1, 5)?;
        let end = api.game_base.checked_add(api.image_size)?;
        if site < api.game_base || site.checked_add(0x48)? > end {
            return None;
        }
        let mut code = [0u8; 0x48];
        if !mem.read(site, &mut code) {
            return None;
        }
        if code[0x22..0x25] != [0x83, 0xc1, 0x47]
            || code[0x38..0x48]
                != [
                    0x48, 0x0f, 0xaf, 0x81, 0x78, 4, 0, 0, 0x48, 3, 0x81, 0x70, 4, 0, 0, 0xc3,
                ]
        {
            return None;
        }
        let stride = resolve_rip(&mem, site + 0x14, 3, 7)?;
        (stride >= api.game_base
            && stride.checked_add(0x24)? <= end
            && resolve_rip(&mem, site + 0x1b, 3, 7)? == stride + 0xc
            && resolve_rip(&mem, site + 0x31, 3, 7)? == stride + 0x1c)
            .then_some(stride)
    })();
    anchors.g_subtitle_manager_slot = (|| {
        let end = api.game_base.checked_add(api.image_size)?;
        let valid = |slot: usize| {
            (slot >= api.game_base && slot % 8 == 0 && slot.checked_add(8)? <= end).then_some(slot)
        };
        if let Some(addr) = raws(PAT_SUBTITLE_MGR_INIT) {
            if let Some(slot) = resolve_rip(&mem, addr + 0x1F, 3, 7).and_then(valid) {
                return Some(slot);
            }
        }
        let addr = raws(PAT_SUBTITLE_MGR_SHUTDOWN)?;
        resolve_rip(&mem, addr + 5, 3, 7).and_then(valid)
    })();
    // 两份电台特征里至少一个、以及时钟，才算电台探针就绪。
    let _ = raws(PAT_AUDIO_IS_MUSIC_PLAYING_HASH);
    anchors.has_radio = anchors.g_radio_manager_slot.is_some()
        && anchors.g_radio_clock_mgr_slot.is_some();
    anchors.has_speech = anchors.vt_speech_sound.is_some()
        && anchors.g_active_speech_pool_slot.is_some()
        && anchors.g_sound_pool_buckets_slot.is_some()
        && anchors.g_sound_slot_stride.is_some();
    anchors
}

/// 认识的锚点：(名字, 解出来的地址)。`anchor_count` 和启动日志里的缺失清单
/// 共用这一张表，免得两处漏一个。
fn anchor_status(anchors: &Anchors) -> [(&'static str, Option<usize>); 21] {
    [
        ("radio_manager", anchors.g_radio_manager_slot),
        ("radio_clock_mgr", anchors.g_radio_clock_mgr_slot),
        ("sound_pool_buckets", anchors.g_sound_pool_buckets_slot),
        ("sound_slot_stride", anchors.g_sound_slot_stride),
        ("vt_speech_sound", anchors.vt_speech_sound),
        ("vt_scanner_speech_phrase", anchors.vt_scanner_speech_phrase),
        ("active_speech_pool", anchors.g_active_speech_pool_slot),
        ("player_radio_entity", anchors.fn_get_player_radio_entity),
        ("police_scanner", anchors.g_police_scanner),
        ("resolve_ped_handle", anchors.fn_resolve_ped_handle),
        ("get_speech_audio_entity", anchors.fn_get_speech_audio_entity),
        ("get_ped_wanted_level", anchors.fn_get_ped_wanted_level),
        ("get_ped_wanted_object", anchors.fn_get_ped_wanted_object),
        ("wanted_level_offset", anchors.wanted_level_offset),
        ("scanner_fe", anchors.g_scanner_fe),
        ("scanner_pos", anchors.g_scanner_pos),
        ("scanner_ped_pool", anchors.g_scanner_ped_pool_slot),
        ("scanner_vehicle_pool", anchors.g_scanner_vehicle_pool_slot),
        ("ped_components", anchors.g_ped_components),
        ("scanner_listeners", anchors.g_scanner_listeners),
        ("subtitle_manager", anchors.g_subtitle_manager_slot),
    ]
}

fn anchor_count(anchors: &Anchors) -> (usize, usize) {
    let status = anchor_status(anchors);
    (
        status.iter().filter(|(_, value)| value.is_some()).count(),
        status.len(),
    )
}

/// 没解出来的锚点名：只写「12/14」时看不出缺的是哪两个（比如声音池那两个
/// 缺了，声音扫描就永远是全 0）。
fn missing_anchors(anchors: &Anchors) -> Vec<&'static str> {
    anchor_status(anchors)
        .into_iter()
        .filter_map(|(name, value)| value.is_none().then_some(name))
        .collect()
}

fn valid_wave(wave: u32) -> bool {
    wave != 0 && wave != u32::MAX
}

// ---- 语音音效（NPC / 警频） ----------------------------------------------

const BUCKET_BYTES: usize = 0x8AD0;
const GENERATIONS: usize = 0x6208;
const LIVE_GENERATIONS: usize = 0x7608;
const SOUND_SLOTS: usize = (LIVE_GENERATIONS - GENERATIONS) / 4;
const REQUEST_SLOTS: usize = (GENERATIONS - 0x60A0) / 2;

#[derive(Clone, Copy)]
struct SpeechSound {
    handle: u64,
    wave: u32,
    container: u32,
    elapsed_ms: u32,
    /// 语音总时长（毫秒），警频 wave 撞号时用来区分具体是哪条。
    duration_ms: u32,
}

/// 一次枚举最多上报多少个正在播的声音。
const MAX_ACTIVE_SOUNDS: usize = 48;
/// 声音时长上限（4 小时）：超过就是读错了字段，不是真的在放这么长的声音。
const MAX_SOUND_DURATION_MS: u32 = 4 * 60 * 60 * 1000;
/// 一次轮询最多检查多少个槽位（防止某些构建的容量异常时把探针拖慢）。
const MAX_SCANNED_SLOTS: usize = 2048;

/// 枚举音频引擎里正在播的声音（声音池的槽位）。
///
/// 玩家电台槽位只覆盖车里那台电台：场景里的收音机、场所音响、叠在歌上的 DJ
/// 插播都不在电台槽位里，但它们同样是引擎里「正在播的 sound」——槽位里有
/// 波形哈希、容器哈希、已播时长和总时长。拿这些去库里查，就能认出是哪条录音。
///
/// 这里只读不猜：槽位不可读、状态不是「在播」、请求下标越界的都跳过。
/// 一次声音池扫描走到哪一步：排查「一个声音都没枚举出来」时看是哪道检查全刷掉了。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct SoundScan {
    buckets: u32,
    slots: u32,
    bucket_ok: u32,
    /// vtable 与播放状态都对上的语音音效对象数（有 `vt_speech_sound` 锚点时走这条）。
    vt_ok: u32,
    /// 没有 vtable 锚点时退回接收器路径、起停标志 `flags & 0x25 == 1` 的槽位数。
    flags_ok: u32,
    accepted: u32,
    /// 通过校验之后被拒的三种原因（payload 读不到 / wave 非法 / 时长不合法）。
    bad_payload: u32,
    bad_wave: u32,
    bad_time: u32,
    /// 第一个被拒样本的原始值（布局对不上时一眼能看出来）。
    sample_wave: u32,
    sample_elapsed_ms: u32,
    sample_duration_ms: u32,
}

impl SoundScan {
    /// 日志节流键：只看结论性的计数（扫描量、接受数、有没有通过 vtable / 起停
    /// 这一关、被拒计数与首个样本）。`bucket_ok` / `vt_ok` / `flags_ok` 这类
    /// 随场景里正在播的声音数浮动的统计不算在内——把它们算进 key 等于每 10 秒
    /// 固定刷一行。
    fn log_key(&self) -> (u32, u32, u32, bool, bool, u32, u32, u32, u32, u32, u32) {
        (
            self.buckets,
            self.slots,
            self.accepted,
            self.vt_ok > 0,
            self.flags_ok > 0,
            self.bad_payload,
            self.bad_wave,
            self.bad_time,
            self.sample_wave,
            self.sample_elapsed_ms,
            self.sample_duration_ms,
        )
    }
}

fn active_sounds(
    mem: &Mem,
    anchors: &Anchors,
    scan: &mut SoundScan,
) -> Vec<crate::game_identity::ActiveSound> {
    let mut out = Vec::new();
    let Some(stride_addr) = anchors.g_sound_slot_stride else {
        return out;
    };
    let Some([stride, req_stride, count]) = mem.copy::<[u32; 3]>(stride_addr) else {
        return out;
    };
    if stride < 0x130 || req_stride < 12 {
        return out;
    }
    let Some(buckets) = anchors.g_sound_pool_buckets_slot.and_then(|slot| mem.ptr(slot)) else {
        return out;
    };
    if buckets < GAME_FLOOR {
        return out;
    }
    // 每 250 ms 扫一次，这里不能做「整块 readable」那种分配（一个 bucket 35 KB、
    // 一个槽位两百多字节）：直接读字段，读不到自然返回 None。
    let mut budget = MAX_SCANNED_SLOTS;
    for bucket_id in 0..count.min(0x10) as usize {
        let Some(bucket) = buckets.checked_add(bucket_id * BUCKET_BYTES) else {
            continue;
        };
        let Some(capacity) = mem.u16(bucket + 0x8AA8) else {
            continue;
        };
        let capacity = capacity as usize;
        if capacity == 0 || capacity > SOUND_SLOTS {
            continue;
        }
        scan.buckets += 1;
        let Some(base) = mem.ptr(bucket + 0x8AB8) else {
            continue;
        };
        let Some(requests) = mem.ptr(bucket + 0x8AC0) else {
            continue;
        };
        let Some(request_count) = mem.u16(bucket + 0x8AAE) else {
            continue;
        };
        let request_count = request_count as usize;
        if request_count == 0 || request_count > REQUEST_SLOTS {
            continue;
        }
        for slot in 0..capacity {
            if budget == 0 {
                return out;
            }
            budget -= 1;
            scan.slots += 1;
            let Some(address) = base.checked_add(slot * stride as usize) else {
                continue;
            };
            let bucket_tag = mem.u8(address + 0x7E) == Some(bucket_id as u8);
            if bucket_tag {
                scan.bucket_ok += 1;
            }
            let request = if let Some(vt) = anchors.vt_speech_sound {
                // 语音音效对象（SpeechSound）：vtable `0x65F93A0`、+0xFE 播放状态
                // （& 3 == 2 才是在播）、+0x128 才是带 wave/container 的请求下标。
                // +0xD4 那个请求只带起停标志，payload 里的 wave 恒为 0（4.36 日志：
                // flags_ok 全过、wave 全拒），不能拿它读 wave/container。
                if mem.ptr(address) != Some(vt)
                    || mem.u8(address + 0xFE).is_none_or(|state| state & 3 != 2)
                {
                    continue;
                }
                scan.vt_ok += 1;
                let Some(request) = mem.u16(address + 0x128).map(usize::from) else {
                    scan.bad_payload += 1;
                    continue;
                };
                request
            } else {
                // 没有 vtable 锚点时退回接收器那条路径：槽位必须属于这个 bucket
                // （上游同样的校验）+ +0xD4 请求 + +0x63A 起停标志。
                if !bucket_tag {
                    continue;
                }
                let Some(request) = mem.u16(address + 0xD4).map(usize::from) else {
                    continue;
                };
                let Some(payload) = requests.checked_add(request * req_stride as usize) else {
                    continue;
                };
                let Some(flags) = mem.u8(payload + 0x63a) else {
                    continue;
                };
                if flags & 0x25 != 1 {
                    continue;
                }
                scan.flags_ok += 1;
                request
            };
            if request >= request_count {
                continue;
            }
            let Some(payload) = requests.checked_add(request * req_stride as usize) else {
                continue;
            };
            let Some([wave, _, container]) = mem.copy::<[u32; 3]>(payload) else {
                scan.bad_payload += 1;
                continue;
            };
            if !valid_wave(wave) {
                if scan.bad_wave == 0 {
                    scan.sample_wave = wave;
                }
                scan.bad_wave += 1;
                continue;
            }
            let Some([elapsed_ms, duration_ms]) = mem.copy::<[u32; 2]>(address + 0x114) else {
                scan.bad_time += 1;
                continue;
            };
            // 时间也得说得通：时长不超过 4 小时、进度不超过时长。
            if duration_ms == 0
                || duration_ms > MAX_SOUND_DURATION_MS
                || elapsed_ms > duration_ms
            {
                if scan.bad_time == 0 && scan.sample_duration_ms == 0 {
                    scan.sample_elapsed_ms = elapsed_ms;
                    scan.sample_duration_ms = duration_ms;
                }
                scan.bad_time += 1;
                continue;
            }
            scan.accepted += 1;
            out.push(crate::game_identity::ActiveSound {
                wave,
                container,
                elapsed_ms,
                duration_ms,
            });
            if out.len() >= MAX_ACTIVE_SOUNDS {
                return out;
            }
        }
    }
    out
}

fn resolve_speech_handle(mem: &Mem, anchors: &Anchors, handle: u64) -> Option<SpeechSound> {
    let generation = handle as u32;
    let slot = (handle >> 32) as usize & 0x7FF;
    let bucket_id = (handle >> 48) as usize & 0xF;
    let high = handle & (1 << 52) != 0;
    if generation == 0 || slot >= SOUND_SLOTS || bucket_id == 0xF {
        return None;
    }
    let stride_addr = anchors.g_sound_slot_stride?;
    let [stride, request_stride, count] = mem.copy::<[u32; 3]>(stride_addr)?;
    let buckets = mem.ptr(anchors.g_sound_pool_buckets_slot?)?;
    if buckets < GAME_FLOOR || bucket_id >= count as usize || stride < 0x130 {
        return None;
    }
    let bucket = buckets.checked_add(bucket_id.checked_mul(BUCKET_BYTES)?)?;
    // 不整块 readable（35 KB 的临时缓冲，每条语音每一拍都要）：直接读字段，
    // 读不到就是 None。
    let capacity = mem.u16(bucket + 0x8AA8)? as usize;
    if slot >= capacity || capacity > SOUND_SLOTS {
        return None;
    }
    let table = if high { LIVE_GENERATIONS } else { GENERATIONS };
    let generation_addr = bucket + table + slot * 4;
    if mem.u32(generation_addr)? != generation {
        return None;
    }
    let base = mem.ptr(bucket + 0x8AB8)?;
    let address = base.checked_add(slot.checked_mul(stride as usize)?)?;
    if base < GAME_FLOOR
        || mem.ptr(address) != anchors.vt_speech_sound
        || mem.u8(address + 0xFE)? & 3 != 2
    {
        return None;
    }
    let request = mem.u16(address + 0x128)? as usize;
    let request_count = mem.u16(bucket + 0x8AAE)? as usize;
    let requests = mem.ptr(bucket + 0x8AC0)?;
    let (wave, container) = if requests >= GAME_FLOOR
        && request < request_count
        && request_count <= REQUEST_SLOTS
        && request_stride >= 12
    {
        let payload = requests.checked_add(request.checked_mul(request_stride as usize)?)?;
        let [wave, _, container] = mem.copy::<[u32; 3]>(payload)?;
        (wave, container)
    } else {
        (0, 0)
    };
    let [elapsed_ms, duration_ms] = mem.copy::<[u32; 2]>(address + 0x114)?;
    (mem.u32(generation_addr)? == generation).then_some(SpeechSound {
        handle,
        wave,
        container,
        elapsed_ms,
        duration_ms,
    })
}

fn speech_sound(mem: &Mem, anchors: &Anchors, player: usize) -> Option<SpeechSound> {
    [0x1C8usize, 0x08, 0x10].into_iter().find_map(|offset| {
        let handle = mem.u64(player.checked_add(offset)?)?;
        resolve_speech_handle(mem, anchors, handle)
    })
}

fn speech_sounds(mem: &Mem, anchors: &Anchors, player: usize) -> Vec<(usize, SpeechSound)> {
    [0x1C8usize, 0x08, 0x10]
        .into_iter()
        .filter_map(|offset| {
            let slot = player.checked_add(offset)?;
            let handle = mem.u64(slot)?;
            Some((slot, resolve_speech_handle(mem, anchors, handle)?))
        })
        .collect()
}

fn speech_playing(mem: &Mem, active: usize) -> bool {
    mem.u8(active + 0x2AC).is_some_and(|bits| bits & 2 != 0)
        && mem.u32(active + 0x214) == Some(5)
}

/// 参考实现 `pointer_list`：头部存数组指针，+8 存 u16 数量/容量。
fn pointer_list(mem: &Mem, header: usize) -> Option<(usize, usize)> {
    let array = mem.ptr(header)?;
    let [count, capacity] = mem.copy::<[u16; 2]>(header.checked_add(8)?)?;
    let bytes = usize::from(count) * 8;
    (count > 0 && count <= capacity && mem.readable(array, bytes))
        .then_some((array, count as usize))
}

/// 警频 dispatch 的候选来源，声明顺序就是参考实现的优先级：
/// 当前报告句 > scanner 活动列表 > 一次性语音 > 活动语音池兜底。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DispatchSource {
    Phrase,
    Scanner,
    OneShot,
    SpeechPool,
}

struct DispatchClip {
    active: usize,
    source: DispatchSource,
    handle: u64,
    speech: GameSpeech,
    elapsed_ms: u32,
    /// 进度连续没变的拍数。
    stalls: u32,
    stopped: bool,
}

/// 同时播报的警频最多两条（与 `radio::POLICE_LANES` 一致）。
const DISPATCH_LANES: usize = 2;

/// 跨轮询保留当前选中的警频片段，避免同一句在多个候选间来回跳。
#[derive(Default)]
struct PoliceSelection {
    selected: [Option<(usize, u32)>; DISPATCH_LANES],
    /// 每个片段上一拍看到的进度 `(active, stream, elapsed_ms, 连续没变的拍数)`。
    elapsed: Vec<(usize, u32, u32, u32)>,
}

struct DispatchSpeech {
    speech: GameSpeech,
    handle: u64,
    elapsed_ms: u32,
}

fn dispatch_sound_playing(sound: &SpeechSound) -> bool {
    !matches!(sound.elapsed_ms, 0 | u32::MAX)
        && (sound.duration_ms == 0 || sound.elapsed_ms < sound.duration_ms)
}

/// 警频 scanner 专用的活动语音槽位读取（参考实现 `read_dispatch`）：
/// 比路人语音放宽可读范围与播放位检查（scanner 槽位 state==5 即算在播），
/// 并在播放器的多个语音槽位里挑与 wave 对得上的那一个音效（含时长）。
/// 只有音效真的在播（已播时间 > 0 且未到时长）才返回：scanner 槽位在排队
/// 或已经结束时仍然留在活动池里，不设这道门槛就会把预排的其它警频全读出来。
fn read_dispatch_speech(
    mem: &Mem,
    anchors: &Anchors,
    active: usize,
) -> Option<DispatchSpeech> {
    if !mem.readable(active, 0x218) || mem.u32(active + 0x214) != Some(5) {
        return None;
    }
    let player = mem.ptr(active + 0x1C8)?;
    if !mem.readable(player, 0xA3C) {
        return None;
    }
    let primary_handle = mem.u64(player + 0x1C8)?;
    let [voice0, voice1, player_wave, context, take] =
        mem.copy::<[u32; 5]>(player + 0xA30)?;
    let sounds = speech_sounds(mem, anchors, player);
    let mut selected: Option<(usize, SpeechSound, (bool, bool))> = None;
    for (slot, sound) in sounds {
        if valid_wave(player_wave)
            && valid_wave(sound.wave)
            && (sound.wave ^ player_wave) & 0x1FFF_FFFF != 0
        {
            continue;
        }
        let playing = dispatch_sound_playing(&sound);
        let rank = (!playing, !valid_wave(sound.wave));
        if selected.as_ref().is_none_or(|(_, _, best)| rank < *best) {
            selected = Some((slot, sound, rank));
        }
    }
    let request = selected.as_ref().map_or(0, |(_, sound, _)| sound.wave);
    let wave = if valid_wave(player_wave) {
        player_wave
    } else if valid_wave(request) {
        request
    } else {
        0
    };
    let (slot, sound, _) = selected?;
    if !valid_wave(wave) || !dispatch_sound_playing(&sound) {
        return None;
    }
    if mem.ptr(active + 0x1C8) != Some(player)
        || mem.u64(player + 0x1C8) != Some(primary_handle)
        || mem.copy::<[u32; 5]>(player + 0xA30)
            != Some([voice0, voice1, player_wave, context, take])
        || mem.u64(slot) != Some(sound.handle)
    {
        return None;
    }
    let elapsed_ms = sound.elapsed_ms;
    Some(DispatchSpeech {
        handle: sound.handle,
        elapsed_ms,
        speech: GameSpeech {
            container: sound.container,
            wave,
            voices: [voice0, voice1],
            context,
            take,
            duration_ms: sound.duration_ms,
            elapsed: f64::from(elapsed_ms) / 1000.0,
            police: true,
            distance: 0.0,
            speaker: 0,
            police_source: 0,
        },
    })
}

/// 当前报告句（参考实现 `current_phrase`）：报告 → 句子 → 当前短语 → 活动语音槽位。
fn current_scanner_phrase(mem: &Mem, report: usize, speech_type: usize) -> Option<usize> {
    if !mem.readable(report, 0x78) || mem.u32(report + 0x54)? != 5 {
        return None;
    }
    let sentence = mem.ptr(report + 0x70)?;
    if !mem.readable(sentence, 0x90) {
        return None;
    }
    let (phrases, count) = pointer_list(mem, sentence + 0x78)?;
    let current = usize::try_from(mem.i32(sentence + 0x88)?).ok()?;
    if current >= count {
        return None;
    }
    let phrase = mem.ptr(phrases + current * 8)?;
    if !mem.readable(phrase, 0x268)
        || mem.ptr(phrase) != Some(speech_type)
        || mem.u32(phrase + 0x54)? != 5
    {
        return None;
    }
    mem.ptr(phrase + 0x260)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OneShotList {
    capacity: u32,
    count: u32,
    data: usize,
}

impl OneShotList {
    fn read(mem: &Mem, header: usize) -> Option<Self> {
        let [capacity, count] = mem.copy::<[u32; 2]>(header)?;
        let data = mem.ptr(header + 8)?;
        Some(Self {
            capacity,
            count,
            data,
        })
    }

    fn snapshot(self, mem: &Mem) -> Option<Vec<[usize; 3]>> {
        let count = self.count as usize;
        if self.count > self.capacity || count > SOUND_SLOTS * 0xF {
            return None;
        }
        if count == 0 {
            return Some(Vec::new());
        }
        if self.data < GAME_FLOOR || !mem.readable(self.data, count.checked_mul(0x18)?) {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            entries.push(mem.copy::<[usize; 3]>(self.data + index * 0x18)?);
        }
        Some(entries)
    }
}

fn dispatch_stream(speech: &GameSpeech) -> u32 {
    speech.wave & 0x1FFF_FFFF
}

fn add_dispatch_clip(
    mem: &Mem,
    anchors: &Anchors,
    clips: &mut Vec<DispatchClip>,
    active: usize,
    source: DispatchSource,
) {
    if active == 0 || clips.iter().any(|clip| clip.active == active) {
        return;
    }
    let Some(dispatch) = read_dispatch_speech(mem, anchors, active) else {
        return;
    };
    // 同一条音效可能同时挂在报告句和 scanner 列表里，句柄 + stream 相同就只收一次。
    if clips.iter().any(|clip| {
        clip.handle == dispatch.handle
            && dispatch_stream(&clip.speech) == dispatch_stream(&dispatch.speech)
    }) {
        return;
    }
    clips.push(DispatchClip {
        active,
        source,
        handle: dispatch.handle,
        elapsed_ms: dispatch.elapsed_ms,
        speech: dispatch.speech,
        stalls: 0,
        stopped: false,
    });
}

fn collect_scanner_one_shots(
    mem: &Mem,
    anchors: &Anchors,
    scanner: usize,
    clips: &mut Vec<DispatchClip>,
) {
    let Some(header) = scanner.checked_add(0x53A0) else {
        return;
    };
    let Some(list) = OneShotList::read(mem, header) else {
        return;
    };
    let Some(entries) = list.snapshot(mem) else {
        return;
    };
    let before = clips.len();
    for entry in &entries {
        add_dispatch_clip(mem, anchors, clips, entry[0], DispatchSource::OneShot);
    }
    // 读取期间列表被重排或扩容就丢弃这一批，避免拿到错配的槽位。
    let stable = OneShotList::read(mem, header).is_some_and(|again| {
        again == list && list.snapshot(mem).as_deref() == Some(entries.as_slice())
    }) && OneShotList::read(mem, header) == Some(list);
    if !stable {
        clips.truncate(before);
    }
}

/// 兜底：参考实现只在有通缉星级或活动报告、且列表里没有正在播的片段时
/// 才扫活动语音池，并且只认 owner 正好是 scanner+0x248 的槽位。
fn collect_scanner_pool(
    mem: &Mem,
    anchors: &Anchors,
    scanner: usize,
    clips: &mut Vec<DispatchClip>,
) {
    let Some(owner) = scanner.checked_add(0x248) else {
        return;
    };
    let Some(slot) = anchors.g_active_speech_pool_slot else {
        return;
    };
    let Some(pool) = mem.ptr(slot) else {
        return;
    };
    if pool < GAME_FLOOR || !mem.readable(pool, 0x34) {
        return;
    }
    let Some([stride, capacity, used]) = mem.copy::<[u32; 3]>(pool + 8) else {
        return;
    };
    let Some(flags) = mem.ptr(pool + 0x28) else {
        return;
    };
    let Some(mask) = mem.u32(pool + 0x30) else {
        return;
    };
    let Some(data) = mem.ptr(pool) else {
        return;
    };
    if stride != 0x2C0
        || used == 0
        || used > capacity
        || mask == 0
        || !mem.readable(flags, capacity as usize * 4)
        || !mem.readable(data, capacity as usize * stride as usize)
    {
        return;
    }
    let mut remaining = used;
    for index in 0..capacity as usize {
        let flag = mem.u32(flags + index * 4).unwrap_or(0);
        if flag & mask != mask {
            continue;
        }
        let active = data + index * stride as usize;
        if mem.ptr(active + 0x1A8) == Some(owner) {
            add_dispatch_clip(mem, anchors, clips, active, DispatchSource::SpeechPool);
        }
        remaining = remaining.saturating_sub(1);
        if remaining == 0 {
            break;
        }
    }
}

/// 参考实现的选择顺序 `(stopped, source, selected != id)`：优先来源等级，
/// 再优先没卡住的片段，最后保持上一轮的选中项。同时最多选 `DISPATCH_LANES`
/// 条：主路先选，剩下的再给第二路选，两条都按同一套优先级。
fn choose_police_clips(
    clips: &mut [DispatchClip],
    selection: &mut PoliceSelection,
) -> Vec<usize> {
    for clip in clips.iter_mut() {
        let (active, stream) = (clip.active, dispatch_stream(&clip.speech));
        let previous = selection
            .elapsed
            .iter()
            .find(|&&(known_active, known_stream, elapsed, _)| {
                known_active == active && known_stream == stream && elapsed == clip.elapsed_ms
            })
            .map(|&(_, _, _, stalls)| stalls);
        // 进度没变才累计；上一拍没见到就从 0 数起。连续两拍没动才算停（参考实现
        // `stalled_ticks >= 2`）：游戏偶尔一拍读得晚，一拍就把片段判停会让警频字幕闪断。
        clip.stalls = previous.map_or(0, |stalls| stalls.saturating_add(1));
        clip.stopped = clip.stalls >= 2;
    }
    selection.elapsed = clips
        .iter()
        .map(|clip| {
            (
                clip.active,
                dispatch_stream(&clip.speech),
                clip.elapsed_ms,
                clip.stalls,
            )
        })
        .collect();
    let mut chosen: Vec<usize> = Vec::with_capacity(DISPATCH_LANES);
    for lane in 0..DISPATCH_LANES {
        let mut best: Option<((bool, DispatchSource, bool), usize)> = None;
        for (index, clip) in clips.iter().enumerate() {
            if chosen.contains(&index) {
                continue;
            }
            let key = (clip.active, dispatch_stream(&clip.speech));
            let current = selection.selected[lane] == Some(key);
            if clip.stopped && !current {
                continue;
            }
            let rank = (clip.stopped, clip.source, !current);
            if best.as_ref().is_none_or(|(priority, _)| rank < *priority) {
                best = Some((rank, index));
            }
        }
        let Some((_, index)) = best else {
            break;
        };
        chosen.push(index);
        let clip = &clips[index];
        selection.selected[lane] = Some((clip.active, dispatch_stream(&clip.speech)));
    }
    for lane in chosen.len()..DISPATCH_LANES {
        selection.selected[lane] = None;
    }
    chosen
}

/// 读取当前正在播报的警频（参考实现 `dispatch_clips`）：
/// 报告列表的当前句 > scanner 活动列表 > 一次性语音；列表里不够两条时，
/// 才在有通缉星级或活动报告的前提下扫活动语音池兜底凑第二条。
fn read_police_dispatch(
    mem: &Mem,
    anchors: &Anchors,
    selection: &mut PoliceSelection,
) -> Vec<GameSpeech> {
    let Some(scanner) = anchors.g_police_scanner else {
        selection.selected = [None; DISPATCH_LANES];
        selection.elapsed.clear();
        return Vec::new();
    };
    if !mem.readable(scanner, 0x53B0) {
        selection.selected = [None; DISPATCH_LANES];
        selection.elapsed.clear();
        return Vec::new();
    }
    let mut clips = Vec::new();
    let mut reports = 0usize;
    if let Some((array, count)) = pointer_list(mem, scanner + 0x5390) {
        reports = count;
        if let Some(speech_type) = anchors.vt_scanner_speech_phrase {
            for index in 0..count {
                let Some(report) = mem.ptr(array + index * 8) else {
                    continue;
                };
                let Some(active) = current_scanner_phrase(mem, report, speech_type) else {
                    continue;
                };
                add_dispatch_clip(mem, anchors, &mut clips, active, DispatchSource::Phrase);
            }
        }
    }
    collect_scanner_one_shots(mem, anchors, scanner, &mut clips);
    if let Some((array, count)) = pointer_list(mem, scanner + 0x248 + 0x10) {
        for index in 0..count {
            let Some(active) = mem.ptr(array + index * 8) else {
                continue;
            };
            add_dispatch_clip(mem, anchors, &mut clips, active, DispatchSource::Scanner);
        }
    }
    // 上游 `dispatch_clips` 的 `allow_pool_scan`：wanted > 0 或已经有播报时，
    // 才去把 scanner 的备用语音池也捞一遍。消星之后追捕还没结束（警情分数还在）
    // 时也算 wanted。
    let wanted = crate::wanted::pursuit_active();
    if (wanted || reports > 0) && clips.len() < DISPATCH_LANES {
        collect_scanner_pool(mem, anchors, scanner, &mut clips);
    }
    choose_police_clips(&mut clips, selection)
        .into_iter()
        .map(|index| {
            let mut speech = clips[index].speech.clone();
            speech.police_source = match clips[index].source {
                DispatchSource::Phrase => 1,
                DispatchSource::Scanner => 2,
                DispatchSource::OneShot => 3,
                DispatchSource::SpeechPool => 4,
            };
            speech
        })
        .collect()
}

/// 一条活动语音槽位（路人语音）：`wave` 优先取播放器上的值，
/// 缺失时退回音效请求里的 wave。
fn read_speech(mem: &Mem, anchors: &Anchors, active: usize) -> Option<GameSpeech> {
    if !mem.readable(active, 0x2B0) || !speech_playing(mem, active) {
        return None;
    }
    if let Some(scanner) = anchors.g_police_scanner {
        if mem.ptr(active + 0x1A8) == scanner.checked_add(0x248) {
            return None;
        }
    }
    let player = mem.ptr(active + 0x1C8)?;
    if !mem.readable(player, 0xA44) {
        return None;
    }
    let handle = mem.u64(player + 0x1C8)?;
    let sound = speech_sound(mem, anchors, player);
    let request = sound.as_ref().map_or(0, |sound| sound.wave);
    let [voice0, voice1, npc_wave, context, take] = mem.copy::<[u32; 5]>(player + 0xA30)?;
    let wave = if valid_wave(npc_wave) {
        npc_wave
    } else if valid_wave(request) {
        request
    } else {
        0
    };
    if wave == 0 && (!valid_wave(context) || take == 0) {
        return None;
    }
    if valid_wave(wave) && valid_wave(request) && (wave ^ request) & 0x1FFF_FFFF != 0 {
        return None;
    }
    if mem.ptr(active + 0x1C8) != Some(player) || mem.u64(player + 0x1C8) != Some(handle) {
        return None;
    }
    let sound = sound?;
    let elapsed = sound.elapsed_ms;
    if elapsed == u32::MAX {
        return None;
    }
    let container = sound.container;
    (wave != 0).then_some(GameSpeech {
        container,
        wave,
        voices: [voice0, voice1],
        context,
        take,
        duration_ms: sound.duration_ms,
        elapsed: f64::from(elapsed) / 1000.0,
        police: false,
        distance: 0.0,
        speaker: 0,
        police_source: 0,
    })
}

/// per-ped 路径：从附近 ped 的语音实体里读活动语音（与参考实现一致）。
fn read_ped_speeches(
    mem: &Mem,
    anchors: &Anchors,
    peds: &[super::game_data::NearbyPed],
) -> Vec<GameSpeech> {
    let mut out = Vec::new();
    let (Some(resolve_addr), Some(get_speech_addr)) = (
        anchors.fn_resolve_ped_handle,
        anchors.fn_get_speech_audio_entity,
    ) else {
        return out;
    };
    let resolve: unsafe extern "C" fn(*const [u64; 2]) -> *mut std::ffi::c_void =
        unsafe { std::mem::transmute(resolve_addr) };
    let get_speech: unsafe extern "C" fn(u32) -> *mut std::ffi::c_void =
        unsafe { std::mem::transmute(get_speech_addr) };
    for ped in peds {
        let handle = [ped.a, ped.b];
        let cped = unsafe { resolve(handle.as_ptr() as *const [u64; 2]) } as usize;
        if cped < GAME_FLOOR || !mem.readable(cped, 0xA0) {
            continue;
        }
        let Some(audio_id) = mem.u32(cped + 0x9C) else {
            continue;
        };
        let speech = unsafe { get_speech(audio_id) } as usize;
        if speech < GAME_FLOOR || !mem.readable(speech, 0x60) {
            continue;
        }
        // 参考实现 `running(speech)`：flags & 6 == 2 才是在播。
        if !mem
            .u32(speech + 0x58)
            .is_some_and(|flags| flags & 6 == 2)
        {
            continue;
        }
        let count = mem.u16(speech + 0x18).unwrap_or(0) as usize;
        let array = mem.ptr(speech + 0x10).unwrap_or(0);
        if count == 0
            || count > 16
            || array < GAME_FLOOR
            || !mem.readable(array, count * 8)
        {
            continue;
        }
        for index in 0..count {
            let Some(active) = mem.ptr(array + index * 8) else {
                continue;
            };
            if let Some(mut speech) = read_speech(mem, anchors, active) {
                speech.police = false;
                speech.distance = ped.distance;
                speech.speaker = ped.speaker;
                out.push(speech);
                if out.len() >= 8 {
                    return out;
                }
            }
        }
    }
    out
}

fn read_speeches(
    mem: &Mem,
    anchors: &Anchors,
    selection: &mut PoliceSelection,
) -> Vec<GameSpeech> {
    let police = read_police_dispatch(mem, anchors, selection);
    // per-ped 路径可用时只看附近 ped 的语音（远处/背景的人天然被挡掉）；
    // 原生不可用或锚点缺失时退回活动语音池，保持原来的兜底行为。
    let (nearby_ready, nearby) = super::game_data::nearby_peds();
    let mut out = if nearby_ready
        && anchors.fn_resolve_ped_handle.is_some()
        && anchors.fn_get_speech_audio_entity.is_some()
    {
        read_ped_speeches(mem, anchors, &nearby)
    } else {
        read_pool_speeches(mem, anchors)
    };
    // 附近 ped 只有路人；警频通话由 scanner 列表单独读取，再补进结果（最多两条）。
    if !police.is_empty() {
        merge_pool_police_speeches(&mut out, police);
    }
    out
}

/// 把活动语音池里的警频通话补进 per-ped 的结果（按 container+wave 去重，最多 8 条）。
fn merge_pool_police_speeches(out: &mut Vec<GameSpeech>, pool: Vec<GameSpeech>) {
    for speech in pool {
        if !speech.police {
            continue;
        }
        let duplicate = out
            .iter()
            .any(|known| known.container == speech.container && known.wave == speech.wave);
        if !duplicate {
            out.push(speech);
            if out.len() >= 8 {
                break;
            }
        }
    }
}

fn read_pool_speeches(mem: &Mem, anchors: &Anchors) -> Vec<GameSpeech> {
    let mut out = Vec::new();
    let Some(slot) = anchors.g_active_speech_pool_slot else {
        return out;
    };
    let Some(pool) = mem.ptr(slot) else {
        return out;
    };
    if pool < GAME_FLOOR || !mem.readable(pool, 0x34) {
        return out;
    }
    let Some([stride, capacity, used]) = mem.copy::<[u32; 3]>(pool + 8) else {
        return out;
    };
    let Some(flags) = mem.ptr(pool + 0x28) else {
        return out;
    };
    let Some(mask) = mem.u32(pool + 0x30) else {
        return out;
    };
    let Some(data) = mem.ptr(pool) else {
        return out;
    };
    if stride != 0x2C0
        || used == 0
        || used > capacity
        || mask == 0
        || !mem.readable(flags, capacity as usize * 4)
        || !mem.readable(data, capacity as usize * stride as usize)
    {
        return out;
    }
    let scanner_owner = anchors
        .g_police_scanner
        .and_then(|scanner| scanner.checked_add(0x248));
    for index in 0..capacity as usize {
        let flag = mem.u32(flags + index * 4).unwrap_or(0);
        if flag & mask != mask {
            continue;
        }
        let active = data + index * stride as usize;
        // 警频 dispatch 由 scanner 列表单独读取；池里属于 scanner 的槽位跳过，
        // 免得把预排/无关的警频通话当成路人语音或当前播报。
        if scanner_owner.is_some_and(|owner| mem.ptr(active + 0x1A8) == Some(owner)) {
            continue;
        }
        if let Some(speech) = read_speech(mem, anchors, active) {
            out.push(speech);
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

// ---- 原生剧情字幕 / 活动音源池 ----------------------------------------------

const NATIVE_SUBTITLE_BUCKETS: usize = 5;
const NATIVE_SUBTITLE_MAX_PER_BUCKET: usize = 64;

/// 游戏原生剧情字幕当前在屏行数（0 = 没有 / 读不到；最多 4 行）。
fn read_native_subtitles(mem: &Mem, anchors: &Anchors) -> u8 {
    let Some(slot) = anchors.g_subtitle_manager_slot else {
        return 0;
    };
    let Some(mgr) = mem.ptr(slot) else {
        return 0;
    };
    if mgr < GAME_FLOOR || mem.u8(mgr + 0x9E0) == Some(1) {
        return 0;
    }
    let mut buckets = [0u8; NATIVE_SUBTITLE_BUCKETS * 16];
    if !mem.read(mgr + 0x08, &mut buckets) {
        return 0;
    }
    let mut total = 0usize;
    for chunk in buckets.chunks_exact(16) {
        let cap = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
        let count = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
        if count > NATIVE_SUBTITLE_MAX_PER_BUCKET || (count > 0 && count > cap) {
            return 0;
        }
        total += count;
    }
    total.min(4) as u8
}

fn read_block<const N: usize>(mem: &Mem, addr: usize) -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    (addr >= GAME_FLOOR && mem.read(addr, &mut bytes)).then_some(bytes)
}

// LeonidaCue 活动音源池（1.0.2.1 绝对偏移，与站台表一样按构建固定）。
const LIVE_POOL_SLOT: usize = 0x9af2_9f8;
const LIVE_POOL_BITS: usize = 0x9aeb_630;
const LIVE_POOL_TYPES: usize = 0x9aeb_630 + 0xaa8;
const LIVE_POOL_BANKS: usize = 0xa924_6e8;
const LIVE_POOL_NODE_TYPE: usize = 0x65f4_e20;
const LIVE_POOL_MAX_SLOTS: usize = 2048;
const LIVE_POOL_MAX_SOURCES: usize = 16;

struct LivePoolSource {
    stream: u32,
    elapsed_ms: u32,
}

/// 从一个活跃节点取 stream 号（低 29 位）和已播毫秒：多层 stem 与独立音源两条
/// 校验路径照 LeonidaCue `live_radio::stem` / `voice_probe::standalone`。
fn live_source_node(
    mem: &Mem,
    banks: usize,
    node: usize,
    n: &[u8; 0x120],
) -> Option<LivePoolSource> {
    let block_u16 = |off: usize| u16::from_le_bytes([n[off], n[off + 1]]);
    let block_u32 = |off: usize| u32::from_le_bytes([n[off], n[off + 1], n[off + 2], n[off + 3]]);
    let block_ptr = |off: usize| -> usize {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&n[off..off + 8]);
        usize::from_le_bytes(raw)
    };
    let clip = block_ptr(0x70);
    let decoder = block_ptr(0x60);
    let bank = block_u16(0x68);
    let ord = block_u16(0x6a);
    let channels = block_u16(0x78);
    let rate = block_u16(0xbc);
    let length = block_u32(0xd8);
    let sample = block_u32(0xac);
    if clip == 0
        || decoder == 0
        || bank >= 32768
        || rate == 0
        || length == 0
        || sample >= length
    {
        return None;
    }
    let control = block_u16(0x34);
    let (stream, elapsed_ms) = if control < 4 && ord == 1 && (1..=2).contains(&channels) {
        let fmt = read_block::<32>(mem, clip)?;
        if fmt[28] != 11
            || u16::from(fmt[29]) != channels
            || u16::from_le_bytes([fmt[8], fmt[9]]) != rate
            || u32::from_le_bytes([fmt[0], fmt[1], fmt[2], fmt[3]]) != length
        {
            return None;
        }
        let bank_slot = banks.checked_add(bank as usize * 0x868)?.checked_add(8)?;
        let resource = mem.ptr(bank_slot)?;
        if resource < GAME_FLOOR {
            return None;
        }
        let refs = read_block::<24>(mem, resource.checked_add(0x30)?)?;
        let header_ptr = usize::from_le_bytes(refs[0..8].try_into().ok()?);
        let header = read_block::<16>(mem, header_ptr)?;
        if u32::from_le_bytes([header[0], header[1], header[2], header[3]]) != 0x5441_4441
            || header[6] != 0x25
            || u32::from_le_bytes([header[8], header[9], header[10], header[11]]) != 2
        {
            return None;
        }
        let table = usize::from_le_bytes(refs[16..24].try_into().ok()?);
        let word = mem.u32(table.checked_add(4)?)?;
        if mem.ptr(bank_slot)? != resource
            || mem.u32(node.checked_add(0x68)?) != Some(block_u32(0x68))
            || mem.ptr(node.checked_add(0x70)?) != Some(clip)
        {
            return None;
        }
        let stream = word & 0x1fff_ffff;
        let elapsed_ms =
            ((u64::from(sample) * 1000) / (u64::from(rate) * u64::from(channels))) as u32;
        (stream, elapsed_ms)
    } else if channels == 1 && ord < 32768 && (rate == 32000 || rate == 48000) {
        let fmt = read_block::<32>(mem, clip)?;
        if fmt[28] != 11
            || u16::from_le_bytes([fmt[8], fmt[9]]) != rate
            || u32::from_le_bytes([fmt[0], fmt[1], fmt[2], fmt[3]]) != length
        {
            return None;
        }
        let bank_slot = banks.checked_add(bank as usize * 0x868)?.checked_add(8)?;
        let resource = mem.ptr(bank_slot)?;
        if resource < GAME_FLOOR {
            return None;
        }
        let refs = read_block::<24>(mem, resource.checked_add(0x30)?)?;
        let header_ptr = usize::from_le_bytes(refs[0..8].try_into().ok()?);
        let header = read_block::<16>(mem, header_ptr)?;
        if u32::from_le_bytes([header[0], header[1], header[2], header[3]]) != 0x5441_4441
            || header[6] != 2
        {
            return None;
        }
        let num = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        let table = usize::from_le_bytes(refs[16..24].try_into().ok()?);
        let header_size =
            u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
        if table == 0 || num <= ord as usize || num > 32768 || header_size < 32 + 4 * num {
            return None;
        }
        let word = mem.u32(table + 4 * ord as usize)?;
        if mem.u32(node.checked_add(0x68)?) != Some(block_u32(0x68))
            || mem.ptr(node.checked_add(0x70)?) != Some(clip)
        {
            return None;
        }
        let stream = word & 0x1fff_ffff;
        let elapsed_ms = ((u64::from(sample) * 1000) / u64::from(rate)) as u32;
        (stream, elapsed_ms)
    } else {
        return None;
    };
    (stream != 0).then_some(LivePoolSource {
        stream,
        elapsed_ms,
    })
}

/// 枚举活动音源池里正在播的音源（stream 低 29 位 + 播放进度）。
fn active_live_sources(mem: &Mem) -> Vec<crate::game_identity::LiveSource> {
    let base = mem.api.game_base;
    let Some(pool) = base.checked_add(LIVE_POOL_SLOT) else {
        return Vec::new();
    };
    let Some(pool_base) = mem.ptr(pool) else {
        return Vec::new();
    };
    let Some(count) = mem.u32(pool + 8) else {
        return Vec::new();
    };
    let Some(stride) = mem.u32(pool + 12) else {
        return Vec::new();
    };
    let count = count as usize;
    let stride = stride as usize;
    if pool_base < GAME_FLOOR
        || count == 0
        || count > LIVE_POOL_MAX_SLOTS
        || !(512..=65536).contains(&stride)
    {
        return Vec::new();
    }
    let Some(bits_addr) = base.checked_add(LIVE_POOL_BITS) else {
        return Vec::new();
    };
    let Some(types_addr) = base.checked_add(LIVE_POOL_TYPES) else {
        return Vec::new();
    };
    let Some(banks) = base
        .checked_add(LIVE_POOL_BANKS)
        .and_then(|addr| mem.ptr(addr))
    else {
        return Vec::new();
    };
    if banks < GAME_FLOOR {
        return Vec::new();
    }
    let mut bits = [0u8; 256];
    let mut types = [0u8; LIVE_POOL_MAX_SLOTS];
    if !mem.read(bits_addr, &mut bits) || !mem.read(types_addr, &mut types) {
        return Vec::new();
    }
    let node_type = base.checked_add(LIVE_POOL_NODE_TYPE).unwrap_or(0);
    let mut seen: Vec<u32> = Vec::new();
    let mut out = Vec::new();
    for slot in 0..count {
        if bits[slot / 8] & (1 << (slot % 8)) == 0 || types[slot] != 0 {
            continue;
        }
        let Some(node) = slot
            .checked_mul(stride)
            .and_then(|offset| pool_base.checked_add(offset))
        else {
            continue;
        };
        if mem.ptr(node) != Some(node_type) {
            continue;
        }
        let Some(block) = read_block::<0x120>(mem, node) else {
            continue;
        };
        let Some(source) = live_source_node(mem, banks, node, &block) else {
            continue;
        };
        if seen.contains(&source.stream) {
            continue;
        }
        seen.push(source.stream);
        out.push(crate::game_identity::LiveSource {
            stream: source.stream,
            elapsed_ms: source.elapsed_ms,
        });
        if out.len() >= LIVE_POOL_MAX_SOURCES {
            break;
        }
    }
    out
}

// ---- 警频接收器可听性（0 星 Auto 模式） ------------------------------------
//
// 参考 LeonidaSub `engine/police/receiver.rs`（docs/police.md「警频接收器与混音」、
// docs/m0-offsets.md）。全是只读内存访问，在探针线程跑；玩家 CPed 指针由脚本
// 线程解析后放在 `game_data::player_object()`。
//
// 无星时只有确认玩家听得到的警频才出字幕：
// - 前台声音所属对象（音频实体 +0x70）必须等于玩家 CPed 查到的所乘车辆；
// - 或附近车辆 / 行人的空间接收器，最近有效监听点到声源距离不超过设置的最大距离。
// 混音绑定计数、乘车状态、行人前台声音本身都不足以确认。

const RECEIVER_MAX_SOUNDS: usize = SOUND_SLOTS * 0xF;

#[derive(Clone, Copy)]
struct ReceiverSoundHandle {
    bucket_id: usize,
    slot: usize,
    generation: u32,
    generation_offset: usize,
}

impl ReceiverSoundHandle {
    fn decode(handle: u64) -> Option<Self> {
        let generation = handle as u32;
        let slot = (handle >> 32) as usize & 0x7FF;
        let bucket_id = (handle >> 48) as usize & 0xF;
        let table = if handle & (1 << 52) != 0 {
            LIVE_GENERATIONS
        } else {
            GENERATIONS
        };
        (generation != 0 && slot < SOUND_SLOTS && bucket_id != 0xF).then_some(Self {
            bucket_id,
            slot,
            generation,
            generation_offset: table + slot * 4,
        })
    }
}

/// 读一个声音句柄请求的启动/停止标志（`0x63A`），前后核对代际。
fn receiver_request_flags(
    mem: &Mem,
    anchors: &Anchors,
    handle: ReceiverSoundHandle,
) -> Option<u8> {
    let [stride, req_stride, count] = mem.copy::<[u32; 3]>(anchors.g_sound_slot_stride?)?;
    let buckets = mem.ptr(anchors.g_sound_pool_buckets_slot?)?;
    if buckets < GAME_FLOOR
        || handle.bucket_id >= count as usize
        || stride < 0xd6
        || req_stride <= 0x63a
    {
        return None;
    }
    let bucket = buckets.checked_add(handle.bucket_id * BUCKET_BYTES)?;
    let capacity = mem.u16(bucket.checked_add(0x8aa8)?)? as usize;
    let base = mem.ptr(bucket.checked_add(0x8ab8)?)?;
    let requests = mem.ptr(bucket.checked_add(0x8ac0)?)?;
    let request_count = mem.u16(bucket.checked_add(0x8aae)?)? as usize;
    if handle.slot >= capacity || capacity > SOUND_SLOTS || base == 0 {
        return None;
    }
    let generation_addr = bucket.checked_add(handle.generation_offset)?;
    if mem.u32(generation_addr) != Some(handle.generation) {
        return None;
    }
    let sound = base.checked_add(handle.slot.checked_mul(stride as usize)?)?;
    if mem.u8(sound.checked_add(0x7e)?)? as usize != handle.bucket_id {
        return None;
    }
    let index = mem.u16(sound.checked_add(0xd4)?)? as usize;
    if requests == 0 || index >= request_count || request_count > REQUEST_SLOTS {
        return None;
    }
    let flags = mem.u8(
        requests.checked_add(index.checked_mul(req_stride as usize)?.checked_add(0x63a)?)?,
    )?;
    (mem.u32(generation_addr) == Some(handle.generation)).then_some(flags)
}

/// 玩家 `CPed` 所乘车辆的对象指针（`Some(0)` = 步行 / 不在车里，`None` = 读不到）。
fn receiver_player_vehicle(mem: &Mem, anchors: &Anchors, player: usize) -> Option<usize> {
    let tables = anchors.g_ped_components?;
    let id = mem.u32(player.checked_add(0x9c)?)?;
    if id & 0x3e0000 != 0x60000 {
        return None;
    }
    let stride = mem.u32(tables)? as usize;
    let indices = mem.ptr(tables.checked_add(0xc)?)?;
    let data = mem.ptr(tables.checked_add(0x1c)?)?;
    if indices == 0 || data == 0 || stride <= 0x47 {
        return None;
    }
    let offset = (id as usize & 0x1ffff)
        .checked_mul(stride)?
        .checked_add(0x47)?
        .checked_mul(2)?;
    let index = mem.u16(indices.checked_add(offset)?)?;
    if index == u16::MAX {
        return Some(0);
    }
    let component = data.checked_add(0x470)?;
    let base = mem.ptr(component)?;
    let step = mem.ptr(component.checked_add(8)?)?;
    if base == 0 || step < 0x8a0 {
        return None;
    }
    let entry = base.checked_add((index as usize).checked_mul(step)?)?;
    if mem.u8(entry.checked_add(0x10)?)? & 0x20 == 0 {
        return Some(0);
    }
    mem.ptr(entry.checked_add(0x898)?)
}

/// 声源对象到最近有效监听点的距离平方（两组监听器，权重 > 1e-5）。
fn receiver_listener_distance_sq(mem: &Mem, anchors: &Anchors, owner: usize) -> Option<f32> {
    let table = anchors.g_scanner_listeners?;
    let px = f32::from_bits(mem.u32(owner.checked_add(0x70)?)?);
    let py = f32::from_bits(mem.u32(owner.checked_add(0x74)?)?);
    let pz = f32::from_bits(mem.u32(owner.checked_add(0x78)?)?);
    let gx = mem.u16(owner.checked_add(0x7c)?)? as i16;
    let gy = mem.u16(owner.checked_add(0x7e)?)? as i16;
    let xyz = [px + 32.0 * f32::from(gx), py + 32.0 * f32::from(gy), pz];
    let mut best = f32::INFINITY;
    for group in 0..2usize {
        let base = table
            .checked_add(0x30)?
            .checked_add(group.checked_mul(0x10b0)?)?;
        let weight = f32::from_bits(mem.u32(base.checked_add(0x1080)?)?);
        if !weight.is_finite() || weight <= 1e-5 {
            continue;
        }
        let count = mem.u32(base.checked_add(0x280)?)? as usize;
        if count > (0x280 - 0x160) / 0x90 {
            return None;
        }
        for n in 0..count {
            let point = base
                .checked_add(0x1a0)?
                .checked_add(n.checked_mul(0x90)?)?;
            let points = [
                f32::from_bits(mem.u32(point)?),
                f32::from_bits(mem.u32(point.checked_add(4)?)?),
                f32::from_bits(mem.u32(point.checked_add(8)?)?),
            ];
            let distance = (0..3)
                .map(|axis| (points[axis] - xyz[axis]).powi(2))
                .sum::<f32>();
            best = best.min(distance);
        }
    }
    best.is_finite().then_some(best)
}

#[derive(Clone, Copy, PartialEq)]
struct ReceiverSample {
    path: &'static str,
    db: u32,
    metres: Option<u32>,
    range: u32,
    flags: Option<u8>,
}

#[derive(Clone, Copy, PartialEq)]
struct Reception {
    receiver: crate::game_identity::PoliceReceiver,
    reason: &'static str,
    fe: u32,
    pos: u32,
    ped_fe: u32,
    local_fe: u32,
    car_fe: u32,
    ped_pos: u32,
    car_pos: u32,
    /// 属于玩家所乘车辆的空间警频声源数（`car_pos` 里自己那辆车的部分）。
    own_car_pos: u32,
    stopped: u32,
    stale: u32,
    muted: u32,
    raw_local_fe: u32,
    other_car: u32,
    far: u32,
    no_listener: u32,
    vehicle: &'static str,
    sample: Option<ReceiverSample>,
}

impl Default for Reception {
    fn default() -> Self {
        Self {
            receiver: crate::game_identity::PoliceReceiver::Unavailable,
            reason: "mixer",
            fe: 0,
            pos: 0,
            ped_fe: 0,
            local_fe: 0,
            car_fe: 0,
            ped_pos: 0,
            car_pos: 0,
            own_car_pos: 0,
            stopped: 0,
            stale: 0,
            muted: 0,
            raw_local_fe: 0,
            other_car: 0,
            far: 0,
            no_listener: 0,
            vehicle: "unchecked",
            sample: None,
        }
    }
}

struct ReceiverListener {
    player: usize,
    vehicle: Option<usize>,
}

impl Reception {
    /// 诊断日志文本（字段含义见 LeonidaSub docs/police.md 的 `[M3_RX]` 读法）。
    fn diagnostics(&self) -> String {
        let mut text = format!(
            "recv={} fe={} pos={} reason={} vehicle={} car_fe={} own_car_pos={} other_car={} ped_fe={} local_fe={} raw_local_fe={} car_pos={} ped_pos={} stale={} stopped={} inactive={} far={} no_listener={}",
            self.receiver.label(),
            self.fe,
            self.pos,
            self.reason,
            self.vehicle,
            self.car_fe,
            self.own_car_pos,
            self.other_car,
            self.ped_fe,
            self.local_fe,
            self.raw_local_fe,
            self.car_pos,
            self.ped_pos,
            self.stale,
            self.stopped,
            self.muted,
            self.far,
            self.no_listener
        );
        if let Some(sample) = self.sample {
            let metres = sample
                .metres
                .map_or_else(|| "?".to_owned(), |d| d.to_string());
            let flags = sample
                .flags
                .map_or_else(|| "?".to_owned(), |f| format!("{f:02X}"));
            text.push_str(&format!(
                " path={} db={:.1} listener_m={} max_m={:.1} request={}",
                sample.path,
                f32::from_bits(sample.db),
                metres,
                f32::from_bits(sample.range),
                flags
            ));
        }
        text
    }

    /// 日志节流用的稳定状态键：接收器判定与各路计数，不含每拍随玩家移动/场景
    /// 变化的样本部分（`db` / `listener_m` / `max_m` / `request`）。追捕时
    /// `listener_m` 每秒都在变，拿整行做 key 等于每 2 秒固定刷一行。
    fn log_key(&self) -> String {
        let text = self.diagnostics();
        text.split(" db=").next().unwrap_or(&text).to_owned()
    }

    fn member(
        &mut self,
        mem: &Mem,
        anchors: &Anchors,
        address: usize,
        car: bool,
        listener: &ReceiverListener,
    ) -> Option<()> {
        if !mem.readable(address, 0x90) {
            return None;
        }
        let owner = mem.ptr(address.checked_add(0x70)?)?;
        let settings = mem.ptr(address.checked_add(0x88)?)?;
        let control = mem.ptr(address.checked_add(0x48)?)?;
        for (front, count, offset) in [(true, self.fe, 0x80usize), (false, self.pos, 0x78)] {
            if count == 0 {
                continue;
            }
            let Some(handle) = mem
                .ptr(address.checked_add(offset)?)
                .and_then(|raw| ReceiverSoundHandle::decode(raw as u64))
            else {
                continue;
            };
            let local = owner != 0 && owner == listener.player;
            if !car && front && local {
                self.raw_local_fe += 1;
            }
            if owner == 0
                || mem.ptr(address.checked_add(0x40)?).unwrap_or(0) == 0
                || control == 0
                || settings == 0
                || mem
                    .u8(control.checked_add(0x1e)?)
                    .is_none_or(|bits| bits & 8 == 0)
            {
                self.muted += 1;
                continue;
            }
            let db = f32::from_bits(mem.u32(settings.checked_add(4)?)?);
            let flags = receiver_request_flags(mem, anchors, handle);
            let path = match (car, front) {
                (true, true) => "vehicle_fe",
                (true, false) => "vehicle_pos",
                (false, true) => "ped_fe",
                _ => "ped_pos",
            };
            let distance_sq = receiver_listener_distance_sq(mem, anchors, owner);
            let range_bits = mem.u32(settings.checked_add(0x14)?)?;
            let range = f32::from_bits(range_bits);
            if self.sample.is_none() || !front {
                self.sample = Some(ReceiverSample {
                    path,
                    db: db.to_bits(),
                    flags,
                    metres: distance_sq.map(|sq| sq.sqrt().round() as u32),
                    range: range_bits,
                });
            }
            if !(db > -300.0 && db <= 24.0) {
                self.muted += 1;
                continue;
            }
            let Some(flags) = flags else {
                self.stale += 1;
                continue;
            };
            if flags & 0x25 != 1 {
                self.stopped += 1;
                continue;
            }
            if !front {
                let Some(distance) = distance_sq else {
                    self.no_listener += 1;
                    continue;
                };
                if !range.is_finite() || range <= 0.0 || distance > range * range {
                    self.far += 1;
                    continue;
                }
            }
            match (car, front) {
                (true, true) if listener.vehicle == Some(owner) => self.car_fe += 1,
                (true, true) => self.other_car += 1,
                // 车上的空间声源：属于玩家所乘车辆的单独计数（0 星 Auto 只放行
                // 「自己车上的电台」），别人的车仍记在 car_pos。
                (true, false) if listener.vehicle == Some(owner) => self.own_car_pos += 1,
                (true, false) => self.car_pos += 1,
                (false, true) => {
                    self.ped_fe += 1;
                    if local {
                        self.local_fe += 1;
                    }
                }
                (false, false) if !local => self.ped_pos += 1,
                _ => self.muted += 1,
            }
        }
        Some(())
    }

    fn pool(
        &mut self,
        mem: &Mem,
        anchors: &Anchors,
        slot: usize,
        car: bool,
        listener: &ReceiverListener,
    ) -> Option<()> {
        let pool = mem.ptr(slot)?;
        if pool < GAME_FLOOR {
            return None;
        }
        let base = mem.ptr(pool)?;
        let stride = mem.u32(pool.checked_add(8)?)?;
        let capacity = mem.u32(pool.checked_add(0xc)?)? as usize;
        let mut live = mem.u32(pool.checked_add(0x10)?)? as usize;
        let flags = mem.ptr(pool.checked_add(0x28)?)?;
        let mask = mem.u32(pool.checked_add(0x30)?)?;
        if stride != 0xa8 || mask != 0xffffff || live > capacity || capacity > mask as usize {
            return None;
        }
        if live == 0 {
            return Some(());
        }
        if base == 0 || flags == 0 {
            return None;
        }
        let mut batch = [0u8; 256];
        for first in (0..capacity).step_by(batch.len() / 4) {
            let bytes = ((capacity - first) * 4).min(batch.len());
            let at = flags.checked_add(first.checked_mul(4)?)?;
            if !mem.read(at, &mut batch[..bytes]) {
                return None;
            }
            for (n, item) in batch[..bytes].chunks_exact(4).enumerate() {
                let bits = u32::from_le_bytes([item[0], item[1], item[2], item[3]]);
                if bits & mask != mask {
                    continue;
                }
                let index = first + n;
                self.member(
                    mem,
                    anchors,
                    base.checked_add(index.checked_mul(0xa8)?)?,
                    car,
                    listener,
                )?;
                live = live.saturating_sub(1);
                if live == 0 {
                    return (mem.ptr(slot)? == pool).then_some(());
                }
            }
        }
        (mem.ptr(slot)? == pool).then_some(())
    }
}

/// 读 ScannerFE / ScannerPos 两个子混音的绑定计数（表项在混音器管理器里）。
fn receiver_bindings(mem: &Mem, anchors: &Anchors) -> Option<(u32, u32)> {
    let slot = anchors.g_radio_clock_mgr_slot?;
    let manager = mem.ptr(slot)?;
    let fe = mem.u16(anchors.g_scanner_fe?)? as usize;
    let pos = mem.u16(anchors.g_scanner_pos?)? as usize;
    if manager < GAME_FLOOR || fe == pos || fe.max(pos) > i8::MAX as usize {
        return None;
    }
    let capacity = mem.u32(manager.checked_add(0x14)?)? as usize;
    let table = mem.ptr(manager.checked_add(0x18)?)?;
    if table < GAME_FLOOR || fe.max(pos) >= capacity {
        return None;
    }
    let bound = |index: usize| -> Option<u32> {
        let record = table
            .checked_add(index.checked_mul(0x820)?)?
            .checked_add(0x7d4)?;
        let entry = mem.u32(record)? as usize;
        let refs = mem.u32(record.checked_add(12)?)?;
        (entry == index && refs as usize <= RECEIVER_MAX_SOUNDS).then_some(refs)
    };
    let counts = (bound(fe)?, bound(pos)?);
    (mem.ptr(slot)? == manager).then_some(counts)
}

fn scanner_reception(mem: &Mem, anchors: &Anchors, player: usize) -> Reception {
    let Some((fe, pos)) = receiver_bindings(mem, anchors) else {
        return Reception::default();
    };
    let mut r = Reception {
        fe,
        pos,
        ..Reception::default()
    };
    if fe != 0 || pos != 0 {
        // 有绑定才需要扫接收器池；锚点缺了就不能判定（保持 unavailable）。
        let (Some(ped_pool), Some(car_pool)) = (
            anchors.g_scanner_ped_pool_slot,
            anchors.g_scanner_vehicle_pool_slot,
        ) else {
            r.reason = "pool_anchor";
            return r;
        };
        let vehicle = if fe == 0 || player == 0 {
            None
        } else {
            receiver_player_vehicle(mem, anchors, player)
        };
        let listener = ReceiverListener { player, vehicle };
        r.vehicle = match vehicle {
            Some(0) => "on_foot",
            Some(_) => "occupied",
            None if player == 0 => "no_player",
            None if fe == 0 => "unchecked",
            None => "unavailable",
        };
        if ped_pool == car_pool
            || r.pool(mem, anchors, car_pool, true, &listener).is_none()
            || r.pool(mem, anchors, ped_pool, false, &listener).is_none()
        {
            r.reason = "pool_read";
            return r;
        }
    }
    // 行人前台声音、乘车状态或子混音计数本身都不能确认前台接收。
    let (receiver, reason) = if r.car_fe > 0 {
        (crate::game_identity::PoliceReceiver::Frontend, "vehicle_fe")
    } else if r.car_pos > 0 || r.own_car_pos > 0 {
        (
            crate::game_identity::PoliceReceiver::Positional,
            "vehicle_pos",
        )
    } else if r.ped_pos > 0 {
        (
            crate::game_identity::PoliceReceiver::Positional,
            "ped_pos",
        )
    } else {
        let reason = if fe == 0 && pos == 0 {
            "unbound"
        } else if r.no_listener > 0 {
            "no_listener"
        } else if r.far > 0 {
            "out_of_range"
        } else if r.other_car > 0 && player == 0 {
            "no_player"
        } else if r.other_car > 0 && r.vehicle == "unavailable" {
            "vehicle_unavailable"
        } else if r.other_car > 0 {
            "other_vehicle"
        } else if r.ped_fe > 0 {
            "ped_fe_only"
        } else if r.stopped > 0 {
            "stopping"
        } else if r.stale > 0 {
            "stale"
        } else if r.muted > 0 {
            "inactive"
        } else {
            "no_emitter"
        };
        (crate::game_identity::PoliceReceiver::Silent, reason)
    };
    r.receiver = receiver;
    r.reason = reason;
    r
}

// ---- 电台 / 音乐 ----------------------------------------------------------

struct RadioSlot {
    sp: usize,
    state: u32,
    play_time: Option<f64>,
    duration: f64,
    stream318: usize,
}

fn read_slot_play_time(mem: &Mem, anchors: &Anchors, sp: usize) -> Option<f64> {
    let start_time = mem.f64(sp + 0x80)?;
    if !start_time.is_finite() || start_time < 0.0 {
        return None;
    }
    let clock_mgr_base = mem.ptr(anchors.g_radio_clock_mgr_slot?)?;
    if clock_mgr_base < GAME_FLOOR {
        return None;
    }
    let clock_ref = mem.ptr(sp + 0x78)?;
    if clock_ref < GAME_FLOOR {
        return None;
    }
    let clock_id = mem.u16(clock_ref + 0x08)?;
    if clock_id == 0xFFFF || clock_id > 0xCC {
        return None;
    }
    let entry = clock_mgr_base
        .checked_add(0x1660)?
        .checked_add(usize::from(clock_id) * 0x468)?;
    if mem.u8(entry + 0x3490)? == 0 {
        return None;
    }
    let now = mem.f64(entry + 0x3030)?;
    if !now.is_finite() {
        return None;
    }
    let offset = mem.f64(sp + 0x88).unwrap_or(0.0);
    let offset = if offset.is_finite() { offset } else { 0.0 };
    Some(((now - start_time) + offset).max(0.0))
}

/// 电台探针读到的一种结果：真正在放、确认在放/切台（关电台），还是没读出来。
/// 读不出来不能当成「关电台」——否则每次轮询都会把声纹识别刚上的字幕清掉。
enum RadioProbe {
    Playing(GameRadioState),
    Off,
    Unknown,
}

fn read_radio(mem: &Mem, anchors: &Anchors) -> RadioProbe {
    let Some(mgr) = anchors.g_radio_manager_slot.and_then(|slot| mem.ptr(slot)) else {
        return RadioProbe::Unknown;
    };
    if mgr < GAME_FLOOR {
        return RadioProbe::Unknown;
    }
    // 参考实现优先走 lock-free 的 GetPlayerRadioEntity；没有该锚点时退回
    // mgr+0x0F90 的指针槽位。
    let ent = match anchors.fn_get_player_radio_entity {
        Some(function) => {
            let accessor: unsafe extern "C" fn(*mut std::ffi::c_void) -> *mut std::ffi::c_void =
                unsafe { std::mem::transmute(function) };
            let value = unsafe { accessor(mgr as *mut std::ffi::c_void) } as usize;
            if value >= GAME_FLOOR {
                value
            } else {
                mem.ptr(mgr + 0x0F90).unwrap_or(0)
            }
        }
        None => mem.ptr(mgr + 0x0F90).unwrap_or(0),
    };
    if ent < GAME_FLOOR || !mem.readable(ent, 0x3E0) {
        return RadioProbe::Unknown;
    }
    let Some(powered_on) = mem.u8(ent + 0x3D7) else {
        return RadioProbe::Unknown;
    };
    let Some(radio_state) = mem.u32(ent + 0x38C) else {
        return RadioProbe::Unknown;
    };
    if powered_on == 0 || radio_state == 0 || radio_state == 3 {
        return RadioProbe::Off;
    }
    let Some(station) = mem.ptr(ent + 0x01C0) else {
        return RadioProbe::Unknown;
    };
    if station < GAME_FLOOR || !mem.readable(station, 0x3B0) {
        return RadioProbe::Unknown;
    }
    let station_meta = mem.ptr(station + 0x360).unwrap_or(0);
    let station_id = if station_meta >= GAME_FLOOR {
        mem.u32(station_meta + 8).unwrap_or(0)
    } else {
        0
    };
    let play_b = mem.f64(station + 0x398).unwrap_or(0.0);
    let mut best: Option<(i32, RadioSlot)> = None;
    for index in 0..4usize {
        let sp = mem.ptr(station + 0x020 + index * 8).unwrap_or(0);
        if sp < GAME_FLOOR || !mem.readable(sp, 0x360) {
            continue;
        }
        let state = mem.u32(sp + 0x94).unwrap_or(0);
        let t80 = mem.f64(sp + 0x80).unwrap_or(0.0);
        let duration_stream = mem.f64(sp + 0x350).unwrap_or(0.0);
        let stream318 = mem.ptr(sp + 0x318).unwrap_or(0);
        let duration = if duration_stream > 1.0 && duration_stream < MAX_RADIO_SECONDS {
            duration_stream
        } else {
            0.0
        };
        let play_time = read_slot_play_time(mem, anchors, sp);
        let matches_play_b = play_b > 0.0 && t80 > 0.0 && (t80 - play_b).abs() < 0.05;
        let in_bounds = play_time.is_some_and(|pt| duration > 1.0 && pt >= 0.0 && pt <= duration + 1.0);
        let mut score = 0i32;
        if matches_play_b && state == 2 {
            score += 1000;
        } else if matches_play_b {
            score += 400;
        }
        if state == 2 && in_bounds {
            score += 200;
        } else if state == 2 {
            score += 50;
        }
        if stream318 >= GAME_FLOOR && in_bounds {
            score += 100;
        }
        if duration > 1.0 {
            score += 10;
        }
        if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
            best = Some((
                score,
                RadioSlot {
                    sp,
                    state,
                    play_time: play_time.filter(|t| (0.0..MAX_RADIO_SECONDS).contains(t)),
                    duration,
                    stream318,
                },
            ));
        }
    }
    let Some((_, slot)) = best else {
        return RadioProbe::Unknown;
    };
    if slot.state != 2 {
        // 站台/曲目切换中：确认当前没有在放，可以立即清场。
        return RadioProbe::Off;
    }
    let Some(play_time) = slot.play_time else {
        // 播放状态正常但时钟没读出来：不知道放到哪，按「没读出来」处理，
        // 不清字幕（自动模式下会由声纹识别接管）。
        return RadioProbe::Unknown;
    };
    let entry_ptr = mem.ptr(slot.sp + 0x2F8).unwrap_or(0);
    let entry_hash = if entry_ptr >= GAME_FLOOR {
        mem.u32(entry_ptr + 8).unwrap_or(0)
    } else {
        0
    };
    let mut entry_words = [0u32; 8];
    if entry_ptr >= GAME_FLOOR && mem.readable(entry_ptr, 0x20) {
        for (index, word) in entry_words.iter_mut().enumerate() {
            *word = mem.u32(entry_ptr + index * 4).unwrap_or(0);
        }
    }
    let stream_hash = if slot.stream318 >= GAME_FLOOR {
        mem.ptr(slot.stream318 + 0x48)
            .and_then(|p| (p >= GAME_FLOOR).then_some(p))
            .and_then(|p| mem.ptr(p + 0xC0))
            .and_then(|p| (p >= GAME_FLOOR).then_some(p))
            .and_then(|p| mem.u32(p + 4))
            .unwrap_or(0)
    } else {
        0
    };
    if entry_hash == 0 && stream_hash == 0 {
        return RadioProbe::Unknown;
    }
    RadioProbe::Playing(GameRadioState {
        entry_hash,
        stream_hash,
        station: station_id,
        position: play_time.max(0.0),
        duration: slot.duration,
        entry_words,
    })
}

// ---- 轮询线程 -------------------------------------------------------------

/// 探针的锚点健康度（静态）：频道会话头随时能读，不用等探针发出第一帧。
static HEALTH: OnceLock<crate::game_identity::ProbeHealth> = OnceLock::new();

/// 探针的锚点健康度；探针还没起来时返回 `None`。
pub(super) fn health() -> Option<crate::game_identity::ProbeHealth> {
    HEALTH.get().copied()
}

pub(super) fn start(log: &Path) {
    let Some(api) = super::game_data::memory_api() else {
        return;
    };
    let log = log.to_path_buf();
    let _ = thread::Builder::new()
        .name("HearClear game probe".into())
        .spawn(move || run(log, api));
}

fn run(log: std::path::PathBuf, api: MemoryApi) {
    let anchors = resolve_anchors(api);
    // 把引擎侧的通缉读数函数交给脚本线程的通缉星级读取。
    super::game_data::set_wanted_helpers(
        anchors.fn_resolve_ped_handle,
        anchors.fn_get_ped_wanted_level,
        anchors.fn_get_ped_wanted_object,
        anchors.wanted_level_offset,
    );
    let (resolved, total) = anchor_count(&anchors);
    let missing = missing_anchors(&anchors);
    let missing_text = if missing.is_empty() {
        String::new()
    } else {
        format!(" missing=[{}]", missing.join(","))
    };
    let usable = anchors.has_radio || anchors.has_speech;
    let wanted_helpers = anchors.fn_get_ped_wanted_level.is_some();
    let _ = HEALTH.set(crate::game_identity::ProbeHealth {
        resolved,
        total,
        radio: anchors.has_radio,
        speech: anchors.has_speech,
        wanted: wanted_helpers,
    });
    // 锚点健康度按字段写进状态文件：设置程序直接显示「电台✓ 对白✓ 通缉✓」，
    // 不用从日志那句话里正则抠。
    crate::game_data_state::merge_parts(&crate::game_data_state::ProbeParts {
        probe: Some(crate::game_identity::ProbeHealth {
            resolved,
            total,
            radio: anchors.has_radio,
            speech: anchors.has_speech,
            wanted: wanted_helpers,
        }),
        ..Default::default()
    });
    super::record(
        &log,
        &format!(
            "game probe: anchors {resolved}/{total} (radio={}, speech={}, wanted={}){missing_text}",
            anchors.has_radio, anchors.has_speech, wanted_helpers
        ),
    );
    // 把探针结果也写进状态文件和 trace：日志会轮转，这两处不会丢。
    crate::trace::emit(
        "game.probe",
        serde_json::json!({
            "channel": "police",
            "anchors": resolved,
            "total": total,
            "radio": anchors.has_radio,
            "speech": anchors.has_speech,
            "usable": usable,
        }),
    );
    let base_detail = crate::game_data_state::snapshot()
        .map(|state| state.detail)
        .unwrap_or_default();
    let probe_detail = if usable {
        format!(
            "game probe: anchors {resolved}/{total} (radio={}, speech={}, wanted={}){missing_text}",
            anchors.has_radio, anchors.has_speech, wanted_helpers
        )
    } else {
        format!(
            "game probe: no usable anchors ({resolved}/{total}){missing_text} for this game build; audio fingerprint fallback"
        )
    };
    let combined = if base_detail.is_empty() {
        probe_detail
    } else {
        format!("{base_detail}; {probe_detail}")
    };
    crate::game_data_state::note(combined);
    if !usable {
        super::record(
            &log,
            "game probe: no usable anchors for this game build; falling back to audio fingerprints",
        );
        return;
    }
    let mem = Mem { api };
    let mut last_radio = (0u32, 0u32, 0u32);
    // 这一拍所有语音的 (container, wave)：有语音加入/离开才记一行。
    let mut last_speech: Vec<(u32, u32)> = Vec::new();
    // 电台和语音各记各的日志节流，免得语音日志把电台切条目那一行挤掉。
    let mut last_radio_log = Instant::now() - Duration::from_secs(10);
    let mut last_speech_log = Instant::now() - Duration::from_secs(10);
    let mut radio_off_logged = false;
    // 电台槽位时钟卡住检测：上一次读到的位置 + 连续没变的拍数。
    let mut radio_clock_last_pos: Option<f64> = None;
    let mut radio_clock_stalled: u32 = 0;
    // 声音池里「超过 1 秒」的声音（音乐、语音这类）的哈希集合：变了才记一行。
    let mut last_sounds: Vec<(u32, u32, u32)> = Vec::new();
    // 第一次扫描总是记一行（见下面），所以用 Option 和「还没记过」区分开。
    // 只存 `SoundScan::log_key()`（结论性的计数），不存整份扫描统计。
    let mut last_sound_scan: Option<(u32, u32, u32, bool, bool, u32, u32, u32, u32, u32, u32)> =
        None;
    let mut last_sound_scan_log = Instant::now() - Duration::from_secs(10);
    let mut last_sounds_log = Instant::now() - Duration::from_secs(10);
    let mut last_wanted_log: Option<(Option<u8>, bool, Option<i32>)> = None;
    // 警频接收器可听性诊断：文本变了才记（最短隔 2 秒）。
    let mut last_police_rx: Option<String> = None;
    let mut last_police_rx_log = Instant::now() - Duration::from_secs(10);
    let mut last_probe_state: Option<(u32, bool)> = None;
    let mut last_flow: Option<(i32, i32, i32, i32)> = None;
    let mut last_flow_poll = Instant::now() - Duration::from_secs(10);
    let mut last_native_subs: Option<u8> = None;
    let mut last_native_subs_log = Instant::now() - Duration::from_secs(10);
    let mut last_live_key: Option<Vec<u32>> = None;
    let mut last_live_log = Instant::now() - Duration::from_secs(10);
    let mut police_selection = PoliceSelection::default();
    // 声音池枚举最重（最多 2048 槽），按 250 ms 的节奏扫：125 ms 轮询时隔一拍扫一次，
    // 中间那拍沿用上次的结果。
    let mut tick: u64 = 0;
    let mut last_sounds_scan: Vec<crate::game_identity::ActiveSound> = Vec::new();
    loop {
        if !crate::wanted::game_data_enabled() {
            police_selection = PoliceSelection::default();
            GAME_SUSPENDED.store(false, Ordering::Relaxed);
            GAME_SUSPENDED_HARD.store(false, Ordering::Relaxed);
            NATIVE_SUBTITLES.store(0, Ordering::Relaxed);
            publish(GameAudioSnapshot::default());
            thread::sleep(poll_interval());
            continue;
        }
        // 通缉星级/追捕状态变化记一行（警频的闸门以它们为准，排查「第一条/最后一条」靠它）。
        // 消星后围着「星级 0、追捕仍在」的那段显示的是围捕/逃脱通报。
        let stars = crate::wanted::player_stars();
        let pursuit = crate::wanted::pursuit_active();
        let score = crate::wanted::last_score();
        // 消星后残留热度（ViceHook 游戏字段 `police.heat_tier`，读不到为 None）：
        // 和警情分数一样参与 evasion 判定（空心闪星 / 搜寻阶段），同时写进日志。
        let heat = crate::wanted::heat_tier();
        if last_wanted_log != Some((stars, pursuit, heat)) {
            last_wanted_log = Some((stars, pursuit, heat));
            super::record(
                &log,
                &format!(
                    "game probe: wanted stars={stars:?} pursuit={pursuit} score={score:?} heat={heat:?}"
                ),
            );
        }
        // ViceHook 状态（暂停/加载/过场/死亡等）与剧情流：挂起时频道清场。
        let (state_bits, in_view) = super::game_data::poll_game_state();
        let suspend = super::game_data::state_suspends(state_bits);
        GAME_SUSPENDED.store(suspend.is_some(), Ordering::Relaxed);
        GAME_SUSPENDED_HARD.store(suspend == Some(true), Ordering::Relaxed);
        if last_probe_state != Some((state_bits, in_view)) {
            last_probe_state = Some((state_bits, in_view));
            super::record(
                &log,
                &format!(
                    "game probe: state bits=0x{state_bits:08X} suspended={} hard={} in_view={in_view}",
                    suspend.is_some(),
                    suspend == Some(true)
                ),
            );
        }
        if last_flow_poll.elapsed() >= Duration::from_secs(1) {
            last_flow_poll = Instant::now();
            if let Some(flow) = super::game_data::poll_flow_state() {
                let key = (flow.running, flow.ticking, flow.busy, flow.active_nodes);
                if last_flow != Some(key) {
                    last_flow = Some(key);
                    super::record(
                        &log,
                        &format!(
                            "game probe: flow running={} ticking={} busy={} active={}",
                            key.0, key.1, key.2, key.3
                        ),
                    );
                }
            }
        }
        let mut snapshot = GameAudioSnapshot {
            updated: Some(Instant::now()),
            game_suspended: suspend.is_some(),
            health: crate::game_identity::ProbeHealth {
                resolved,
                total,
                radio: anchors.has_radio,
                speech: anchors.has_speech,
                wanted: wanted_helpers,
            },
            ..GameAudioSnapshot::default()
        };
        if anchors.has_speech {
            snapshot.speeches = read_speeches(&mem, &anchors, &mut police_selection);
        }
        // 原生剧情字幕在屏行数（动态避让用）与活动音源池（场景/场所音乐、DJ 插播）。
        snapshot.native_subtitles = read_native_subtitles(&mem, &anchors);
        NATIVE_SUBTITLES.store(snapshot.native_subtitles, Ordering::Relaxed);
        if last_native_subs != Some(snapshot.native_subtitles)
            && last_native_subs_log.elapsed() >= Duration::from_secs(2)
        {
            last_native_subs = Some(snapshot.native_subtitles);
            last_native_subs_log = Instant::now();
            super::record(
                &log,
                &format!(
                    "game probe: native subtitles rows={}",
                    snapshot.native_subtitles
                ),
            );
        }
        snapshot.live_sources = active_live_sources(&mem);
        let live_key: Vec<u32> = snapshot.live_sources.iter().map(|s| s.stream).collect();
        if last_live_key.as_ref() != Some(&live_key)
            && last_live_log.elapsed() >= Duration::from_secs(15)
        {
            last_live_key = Some(live_key);
            last_live_log = Instant::now();
            let text = if snapshot.live_sources.is_empty() {
                "none".to_owned()
            } else {
                snapshot
                    .live_sources
                    .iter()
                    .map(|source| format!("stream=0x{:08X} {}ms", source.stream, source.elapsed_ms))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            super::record(&log, &format!("game probe: live sources {text}"));
        }
        // 声音池里正在播的 sound：场景收音机、场所音响、DJ 插播都不在电台槽位里，
        // 只有这里能看见它们。按 250 ms 的节奏枚举（125 ms 轮询时隔一拍扫一次），
        // 其余拍沿用上次的结果。
        tick = tick.wrapping_add(1);
        if tick % 2 == 1 {
            let mut scan = SoundScan::default();
            last_sounds_scan = active_sounds(&mem, &anchors, &mut scan);
            // 第一次扫描总是记一行，哪怕全 0（全 0 说明桶/步长锚点或容量检查
            // 一开始就没过）；结论性的计数（见 `SoundScan::log_key`）变了才记，
            // 最短隔 10 秒。
            let scan_key = scan.log_key();
            if last_sound_scan.as_ref() != Some(&scan_key)
                && last_sound_scan_log.elapsed() >= Duration::from_secs(30)
            {
                last_sound_scan = Some(scan_key);
                last_sound_scan_log = Instant::now();
                super::record(
                    &log,
                    &format!(
                        "game probe: sounds scan buckets={} slots={} bucket_ok={} vt_ok={} flags_ok={} accepted={} rej payload={} wave={} time={} sample_wave=0x{:08X} sample_time={}ms/{}ms",
                        scan.buckets,
                        scan.slots,
                        scan.bucket_ok,
                        scan.vt_ok,
                        scan.flags_ok,
                        scan.accepted,
                        scan.bad_payload,
                        scan.bad_wave,
                        scan.bad_time,
                        scan.sample_wave,
                        scan.sample_elapsed_ms,
                        scan.sample_duration_ms
                    ),
                );
            }
        }
        snapshot.sounds = last_sounds_scan.clone();
        // 诊断：声音池里时长超过 1 秒的 sound（音乐/语音，脚步这类短音不算）。
        // 场景收音机、场所音响、DJ 插播都在这里；只在集合真的变了才记一行，
        // 最多 5 秒一行、最多 6 条——不然这一行会把日志刷满。
        let long: Vec<&crate::game_identity::ActiveSound> = snapshot
            .sounds
            .iter()
            .filter(|sound| sound.duration_ms >= 1000)
            .collect();
        let key: Vec<(u32, u32, u32)> = long
            .iter()
            .map(|sound| (sound.wave, sound.container, sound.duration_ms))
            .collect();
        if key != last_sounds && last_sounds_log.elapsed() >= Duration::from_secs(20) {
            last_sounds = key;
            last_sounds_log = Instant::now();
            let mut text: Vec<String> = long
                .iter()
                .take(6)
                .map(|sound| {
                    format!(
                        "wave=0x{:08X} container=0x{:08X} {:.1}s/{:.1}s",
                        sound.wave,
                        sound.container,
                        f64::from(sound.elapsed_ms) / 1000.0,
                        f64::from(sound.duration_ms) / 1000.0
                    )
                })
                .collect();
            if long.len() > text.len() {
                text.push(format!("…共 {} 条", long.len()));
            }
            super::record(
                &log,
                &format!("game probe: sounds {}", if text.is_empty() { "none".to_owned() } else { text.join(", ") }),
            );
        }
        if anchors.has_radio {
            match read_radio(&mem, &anchors) {
                RadioProbe::Playing(state) => {
                    // 槽位时钟卡住（游戏暂停、音频淡出）：连续 6 拍（约 1.5 秒）位置
                    // 没动就当作没在读，不让字幕停在卡住的那一句上（参考实现
                    // RADIO_CLOCK_STALL_POLLS = 6）。
                    if radio_clock_last_pos.is_some_and(|last| (state.position - last).abs() < 1e-3)
                    {
                        radio_clock_stalled = radio_clock_stalled.saturating_add(1);
                    } else {
                        radio_clock_last_pos = Some(state.position);
                        radio_clock_stalled = 0;
                    }
                    if radio_clock_stalled >= RADIO_CLOCK_STALL_POLLS {
                        snapshot.radio = None;
                        snapshot.radio_off = false;
                    } else {
                        snapshot.radio = Some(state);
                        snapshot.radio_off = false;
                    }
                }
                RadioProbe::Off => {
                    radio_clock_last_pos = None;
                    radio_clock_stalled = 0;
                    snapshot.radio = None;
                    snapshot.radio_off = true;
                }
                RadioProbe::Unknown => {
                    radio_clock_last_pos = None;
                    radio_clock_stalled = 0;
                    snapshot.radio = None;
                    snapshot.radio_off = false;
                }
            }
        }
        // 电台接收器表的诊断日志在电台/音乐频道线程里写（那边能拿到本频道的
        // 身份索引，能标出 track 哈希有没有对上库）。
        if last_radio_log.elapsed() >= Duration::from_secs(2) {
            if let Some(radio) = &snapshot.radio {
                radio_off_logged = false;
                let key = (radio.entry_hash, radio.stream_hash, radio.station);
                if key != last_radio {
                    last_radio = key;
                    last_radio_log = Instant::now();
                    let words: Vec<String> = radio
                        .entry_words
                        .iter()
                        .map(|word| format!("{word:08X}"))
                        .collect();
                    super::record(
                        &log,
                        &format!(
                            "game probe: radio entry=0x{:08X} stream=0x{:08X} station=0x{:08X} pos={:.2}s/{:.2}s words={}",
                            radio.entry_hash,
                            radio.stream_hash,
                            radio.station,
                            radio.position,
                            radio.duration,
                            words.join(",")
                        ),
                    );
                }
            } else {
                last_radio = (0, 0, 0);
                if snapshot.radio_off && !radio_off_logged {
                    radio_off_logged = true;
                    last_radio_log = Instant::now();
                    super::record(&log, "game probe: radio off");
                }
            }
        }
        if last_speech_log.elapsed() >= Duration::from_secs(10) {
            if snapshot.speeches.is_empty() {
                last_speech.clear();
            } else {
                let mut key: Vec<(u32, u32)> = snapshot
                    .speeches
                    .iter()
                    .map(|speech| (speech.container, speech.wave))
                    .collect();
                key.sort_unstable();
                key.dedup();
                if key != last_speech {
                    last_speech = key;
                    last_speech_log = Instant::now();
                    // 同一拍可能有多条语音同时在播（路人 + 警频）。以前只记
                    // elapsed 最长的那条，另一条（往往正是没匹配上的那条）不会
                    // 出现在日志里；现在把当拍全部列出来，按已播时间从长到短。
                    let mut list: Vec<&GameSpeech> = snapshot.speeches.iter().collect();
                    list.sort_by(|left, right| right.elapsed.total_cmp(&left.elapsed));
                    let text = list
                        .iter()
                        .enumerate()
                        .map(|(index, speech)| {
                            // 警频的播报来源（调度报告句 / 扫描器列表 / 单发登记 / 语音池）：
                            // 排查「不是自己的警频」时先看它走的是哪一路。
                            let source = match speech.police_source {
                                1 => " via=phrase",
                                2 => " via=scanner",
                                3 => " via=oneshot",
                                4 => " via=pool",
                                _ => "",
                            };
                            if index == 0 {
                                format!(
                                    "container=0x{:08X} wave=0x{:08X} elapsed={:.2}s ({} active){source}",
                                    speech.container,
                                    speech.wave,
                                    speech.elapsed,
                                    snapshot.speeches.len()
                                )
                            } else {
                                format!(
                                    "container=0x{:08X} wave=0x{:08X} elapsed={:.2}s{source}",
                                    speech.container, speech.wave, speech.elapsed
                                )
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    super::record(&log, &format!("game probe: speech {text}"));
                }
            }
        }
        // 警频接收器可听性（0 星 Auto 模式）：锚点不齐时按 unavailable，日志写一次。
        let reception = if anchors.scanner_receiver_ready() {
            scanner_reception(&mem, &anchors, super::game_data::player_object())
        } else {
            Reception {
                reason: "anchors",
                ..Reception::default()
            }
        };
        snapshot.police_receiver = reception.receiver;
        // 0 星 Auto 只放行「玩家自己车上的电台」：前台声源属于玩家的车，或者
        // 玩家所乘车辆上的空间声源。
        snapshot.police_own_car = reception.car_fe > 0 || reception.own_car_pos > 0;
        let rx_line = reception.diagnostics();
        // 稳定状态（接收器判定与计数）变了才写（最短隔 2 秒）；状态没变时每
        // 30 秒带一次完整样本（含距离/信号），追捕时不再每 2 秒刷一行。
        let rx_key = reception.log_key();
        let rx_changed = last_police_rx.as_deref() != Some(rx_key.as_str());
        let rx_due = if rx_changed {
            last_police_rx_log.elapsed() >= Duration::from_secs(2)
        } else {
            last_police_rx_log.elapsed() >= Duration::from_secs(30)
        };
        if rx_due {
            last_police_rx = Some(rx_key);
            last_police_rx_log = Instant::now();
            super::record(&log, &format!("game probe: police rx {rx_line}"));
        }
        publish(snapshot);
        thread::sleep(poll_interval());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(container: u32, wave: u32, police: bool) -> GameSpeech {
        GameSpeech {
            container,
            wave,
            voices: [0, 0],
            context: 0,
            take: 0,
            duration_ms: 0,
            elapsed: 0.5,
            police,
            distance: 0.0,
            speaker: 0,
            police_source: 0,
        }
    }

    fn clip(active: usize, source: DispatchSource, wave: u32, elapsed_ms: u32) -> DispatchClip {
        let mut found = speech(1, wave, true);
        found.elapsed = f64::from(elapsed_ms) / 1000.0;
        DispatchClip {
            active,
            source,
            handle: active as u64,
            speech: found,
            elapsed_ms,
            stalls: 0,
            stopped: false,
        }
    }

    #[test]
    fn per_ped_speeches_keep_police_pool_speeches() {
        let mut out = vec![speech(1, 0x10, false)];
        merge_pool_police_speeches(
            &mut out,
            vec![
                speech(2, 0x20, false),      // 路人的池条目，不补
                speech(3, 0x30, true),       // 警频通话，补上
                speech(1, 0x10, true),       // 和已有条目重复，不补
            ],
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|item| item.police && item.wave == 0x30));
        assert!(!out.iter().any(|item| item.wave == 0x20));
    }

    #[test]
    fn dispatch_sound_requires_an_audible_clock() {
        let sound = |elapsed_ms, duration_ms| SpeechSound {
            handle: 1,
            wave: 0x10,
            container: 1,
            elapsed_ms,
            duration_ms,
        };
        assert!(!dispatch_sound_playing(&sound(0, 1000)));
        assert!(!dispatch_sound_playing(&sound(u32::MAX, 1000)));
        assert!(!dispatch_sound_playing(&sound(1000, 1000)));
        assert!(!dispatch_sound_playing(&sound(1200, 1000)));
        assert!(dispatch_sound_playing(&sound(1, 1000)));
        assert!(dispatch_sound_playing(&sound(400, 0)));
    }

    #[test]
    fn dispatch_selection_picks_two_lanes_by_source_priority() {
        let mut selection = PoliceSelection::default();
        let mut clips = vec![
            clip(20, DispatchSource::SpeechPool, 0x20, 100),
            clip(30, DispatchSource::Scanner, 0x30, 200),
            clip(40, DispatchSource::OneShot, 0x40, 300),
            clip(10, DispatchSource::Phrase, 0x10, 400),
        ];
        // 同时播报最多两条：主路取当前报告句，第二路取 scanner 活动列表。
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![3, 1]);
        assert_eq!(
            selection.selected,
            [Some((10, 0x10)), Some((30, 0x30))]
        );
        // 下一轮所有片段都还在播：两条都保持原来的选择。
        for (index, item) in clips.iter_mut().enumerate() {
            item.elapsed_ms += 100 + index as u32;
        }
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![3, 1]);
        // 报告句结束：scanner 列表那条升为主路，池兜底条目补第二路。
        let mut remaining = vec![
            clip(20, DispatchSource::SpeechPool, 0x20, 700),
            clip(30, DispatchSource::Scanner, 0x30, 800),
        ];
        assert_eq!(choose_police_clips(&mut remaining, &mut selection), vec![1, 0]);
        assert_eq!(
            selection.selected,
            [Some((30, 0x30)), Some((20, 0x20))]
        );
    }

    #[test]
    fn dispatch_selection_keeps_two_simultaneous_phrases_and_shrinks_to_one() {
        let mut selection = PoliceSelection::default();
        let mut clips = vec![
            clip(10, DispatchSource::Phrase, 0x10, 100),
            clip(11, DispatchSource::Phrase, 0x11, 150),
            clip(20, DispatchSource::SpeechPool, 0x20, 600),
        ];
        // 两条同时播的报告句都保留，池兜底的第三条不能挤掉它们。
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![0, 1]);
        for item in clips.iter_mut() {
            item.elapsed_ms += 200;
        }
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![0, 1]);
        // 第一条结束：第二条从第二路升为主路，第二路让给剩下的候选。
        let mut remaining = vec![
            clip(11, DispatchSource::Phrase, 0x11, 700),
            clip(20, DispatchSource::SpeechPool, 0x20, 900),
        ];
        assert_eq!(choose_police_clips(&mut remaining, &mut selection), vec![0, 1]);
        assert_eq!(
            selection.selected,
            [Some((11, 0x11)), Some((20, 0x20))]
        );
    }

    #[test]
    fn dispatch_selection_ignores_a_stalled_non_selected_clip() {
        let mut selection = PoliceSelection {
            selected: [None, None],
            // 上一拍已经卡了一拍（进度没变），这一拍还没动就是连续两拍 → 判停。
            elapsed: vec![(10, 0x10, 100, 1)],
        };
        let mut clips = vec![
            clip(10, DispatchSource::Phrase, 0x10, 100), // 已播时间没前进，已卡住
            clip(20, DispatchSource::SpeechPool, 0x20, 50),
        ];
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![1]);
        assert_eq!(selection.selected, [Some((20, 0x20)), None]);
    }

    #[test]
    fn dispatch_selection_tolerates_one_stalled_tick() {
        // 只有一拍没变不算停（参考实现 stalled_ticks >= 2）：读得晚一拍不该把
        // 正在播的报告句判死、让字幕闪断。
        let mut selection = PoliceSelection::default();
        let mut clips = vec![clip(10, DispatchSource::Phrase, 0x10, 100)];
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![0]);
        // 第二拍进度没变：卡了一拍，仍算在播。
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![0]);
        assert!(!clips[0].stopped);
        // 第三拍还是没变：连续两拍卡住 → 判停。
        assert_eq!(choose_police_clips(&mut clips, &mut selection), vec![0]);
        assert!(clips[0].stopped);
    }
}
