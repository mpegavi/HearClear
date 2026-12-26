//! 可选的游戏音频身份探针（只读）。
//!
//! 通过 ViceHook 的 `patternFind` / `memRead` 在游戏 1.0.2.1 的映像里定位电台管理器、
//! 时钟、声音池和活动语音池，轮询当前电台/音乐槽位与语音音效的身份（entry hash、
//! stream id、wave / container）和播放位置，写进全局快照，由各频道在下一包音频前取用。
//! 不注入、不改内存、不调用游戏函数；锚点对不上或接口缺失时只记日志，频道照常走指纹。

use std::{
    ffi::{c_void, CString},
    path::Path,
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use crate::game_identity::{GameAudioSnapshot, GameRadioState, GameSpeech};

use super::game_data::MemoryApi;

const GAME_FLOOR: usize = 0x1_0000_0000;
const MAX_RADIO_SECONDS: f64 = 3.0 * 60.0 * 60.0;
const POLL_INTERVAL: Duration = Duration::from_millis(250);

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
const PAT_ACTIVE_SPEECH_POOL: &str =
    "48 8B 05 ? ? ? ? 83 78 0C 00 0F 84 ? ? ? ? C5 FA 10 35";
const PAT_CANCEL_ALL_POLICE_REPORTS_HASH: &str =
    "48 B9 50 F0 06 4B 90 4E 8F 89 48 89 08 EB CD";
const PAT_RESOLVE_PED_HANDLE: &str =
    "56 48 83 EC 20 E8 ? ? ? ? 48 85 C0 74 1E 48 89 C6 48 8B 00 BA 59 16 82 94 48 89 F1";
const PAT_GET_LAST_PLAYED_SPEECH_INNER: &str =
    "56 48 83 EC 20 31 F6 48 85 C9 74 27 8B 89 ? ? ? ? E8 ? ? ? ? 48 85 C0 74 17 8B 80 ? ? ? ?";

static SNAPSHOT: OnceLock<Mutex<GameAudioSnapshot>> = OnceLock::new();

/// 最近一次探针结果；探针没启动或没更新时 `fresh()` 为假，频道会退回指纹。
pub(super) fn snapshot() -> GameAudioSnapshot {
    SNAPSHOT
        .get()
        .and_then(|slot| slot.lock().ok().map(|guard| guard.clone()))
        .unwrap_or_default()
}

fn publish(next: GameAudioSnapshot) {
    let slot = SNAPSHOT.get_or_init(|| Mutex::new(GameAudioSnapshot::default()));
    if let Ok(mut guard) = slot.lock() {
        *guard = next;
    }
}

#[derive(Default, Clone, Debug)]
struct Anchors {
    g_radio_manager_slot: Option<usize>,
    g_radio_clock_mgr_slot: Option<usize>,
    g_sound_pool_buckets_slot: Option<usize>,
    g_sound_slot_stride: Option<usize>,
    vt_speech_sound: Option<usize>,
    g_active_speech_pool_slot: Option<usize>,
    fn_get_player_radio_entity: Option<usize>,
    g_police_scanner: Option<usize>,
    fn_resolve_ped_handle: Option<usize>,
    fn_get_speech_audio_entity: Option<usize>,
    has_radio: bool,
    has_speech: bool,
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
        if len == 0 || len > 0x40_0000 {
            return false;
        }
        let mut probe = vec![0u8; len];
        self.read(addr, &mut probe)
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

fn anchor_count(anchors: &Anchors) -> (usize, usize) {
    let values = [
        anchors.g_radio_manager_slot,
        anchors.g_radio_clock_mgr_slot,
        anchors.g_sound_pool_buckets_slot,
        anchors.g_sound_slot_stride,
        anchors.vt_speech_sound,
        anchors.g_active_speech_pool_slot,
        anchors.fn_get_player_radio_entity,
        anchors.g_police_scanner,
        anchors.fn_resolve_ped_handle,
        anchors.fn_get_speech_audio_entity,
    ];
    (
        values.iter().filter(|value| value.is_some()).count(),
        values.len(),
    )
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
    if !mem.readable(bucket, BUCKET_BYTES) {
        return None;
    }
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
        || !mem.readable(address, 0x130)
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

/// 警频 scanner 专用的活动语音槽位读取（参考实现 `read_dispatch`）：
/// 比路人语音放宽可读范围与播放位检查（scanner 槽位 state==5 即算在播），
/// 并在播放器的多个语音槽位里挑与 wave 对得上的那一个音效（含时长）。
fn read_dispatch_speech(mem: &Mem, anchors: &Anchors, active: usize) -> Option<GameSpeech> {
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
        let playing = !matches!(sound.elapsed_ms, 0 | u32::MAX)
            && (sound.duration_ms == 0 || sound.elapsed_ms < sound.duration_ms);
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
    if wave == 0 && (!valid_wave(context) || take == 0) {
        return None;
    }
    if mem.ptr(active + 0x1C8) != Some(player)
        || mem.u64(player + 0x1C8) != Some(primary_handle)
        || mem.copy::<[u32; 5]>(player + 0xA30)
            != Some([voice0, voice1, player_wave, context, take])
        || selected
            .as_ref()
            .is_some_and(|(slot, sound, _)| mem.u64(*slot) != Some(sound.handle))
    {
        return None;
    }
    let elapsed_ms = selected.as_ref().map_or(0, |(_, sound, _)| sound.elapsed_ms);
    if elapsed_ms == u32::MAX {
        return None;
    }
    Some(GameSpeech {
        container: selected.as_ref().map_or(0, |(_, sound, _)| sound.container),
        wave,
        voices: [voice0, voice1],
        context,
        take,
        duration_ms: selected.as_ref().map_or(0, |(_, sound, _)| sound.duration_ms),
        elapsed: f64::from(elapsed_ms) / 1000.0,
        police: true,
        distance: 0.0,
        speaker: 0,
    })
}

/// 一条活动语音槽位：与参考实现相同的字段；`wave` 优先取播放器上的值，
/// 缺失时退回音效请求里的 wave，另用 `player+0xA38` 的布局兜底警频用语。
fn read_speech(mem: &Mem, anchors: &Anchors, active: usize) -> Option<GameSpeech> {
    if !mem.readable(active, 0x2B0) || !speech_playing(mem, active) {
        return None;
    }
    let player = mem.ptr(active + 0x1C8)?;
    if !mem.readable(player, 0xA44) {
        return None;
    }
    let handle = mem.u64(player + 0x1C8)?;
    let sound = speech_sound(mem, anchors, player);
    let request = sound.as_ref().map_or(0, |sound| sound.wave);
    // 与参考实现一致：活动池里属于警频 scanner 的槽位才按 dispatch 布局取 wave；
    // 没有 scanner 锚点时按参考实现接受池里所有条目。
    let owner = mem.ptr(active + 0x1A8).unwrap_or(0);
    let police = match anchors.g_police_scanner {
        Some(scanner) => owner
            .checked_sub(scanner)
            .is_some_and(|offset| matches!(offset, 0x248 | 0x55C0)),
        None => true,
    };
    let [voice0, voice1, npc_wave, context, take] = mem.copy::<[u32; 5]>(player + 0xA30)?;
    let dispatch_wave = mem.u32(player + 0xA38).unwrap_or(0);
    let (primary_wave, secondary_wave) = if police {
        (dispatch_wave, npc_wave)
    } else {
        (npc_wave, dispatch_wave)
    };
    let mut wave = if valid_wave(primary_wave) {
        primary_wave
    } else if valid_wave(secondary_wave) {
        secondary_wave
    } else {
        0
    };
    if wave == 0 && valid_wave(request) {
        wave = request;
    }
    if valid_wave(wave) && valid_wave(request) && (wave ^ request) & 0x1FFF_FFFF != 0 {
        return None;
    }
    if wave == 0 && (!valid_wave(context) || take == 0) {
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
        police,
        distance: 0.0,
        speaker: 0,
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

fn read_speeches(mem: &Mem, anchors: &Anchors) -> Vec<GameSpeech> {
    // per-ped 路径可用时只看附近 ped 的语音（远处/背景的人天然被挡掉）；
    // 原生不可用或锚点缺失时退回活动语音池，保持原来的兜底行为。
    let (nearby_ready, nearby) = super::game_data::nearby_peds();
    if nearby_ready
        && anchors.fn_resolve_ped_handle.is_some()
        && anchors.fn_get_speech_audio_entity.is_some()
    {
        let mut out = read_ped_speeches(mem, anchors, &nearby);
        // 附近 ped 只有路人；警频通话在活动语音池里（owner 指向 scanner），
        // per-ped 路径看不到。不补上这一路的话，只用游戏内获取时警频和警情卡
        // 永远没有身份命中。只有认得出 scanner 锚点时才补，免得把路人的池条目
        // 误标成警频。
        if anchors.g_police_scanner.is_some() {
            merge_pool_police_speeches(&mut out, read_pool_speeches(mem, anchors));
        }
        return out;
    }
    read_pool_speeches(mem, anchors)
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
    for index in 0..capacity as usize {
        let flag = mem.u32(flags + index * 4).unwrap_or(0);
        if flag & mask != mask {
            continue;
        }
        let active = data + index * stride as usize;
        // 能认出 scanner 锚点时，属主指向 scanner 的槽位按警频 dispatch 布局读取
        // （可读范围/在播判断比路人语音宽松，sound 也要在多个槽位里按 wave 挑）。
        let owner = mem.ptr(active + 0x1A8).unwrap_or(0);
        let scanner_owned = anchors.g_police_scanner.is_some_and(|scanner| {
            owner
                .checked_sub(scanner)
                .is_some_and(|offset| matches!(offset, 0x248 | 0x55C0))
        });
        let speech = if scanner_owned {
            read_dispatch_speech(mem, anchors, active)
        } else {
            read_speech(mem, anchors, active)
        };
        if let Some(speech) = speech {
            out.push(speech);
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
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
        position: play_time.max(0.0),
        duration: slot.duration,
    })
}

// ---- 轮询线程 -------------------------------------------------------------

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
    let (resolved, total) = anchor_count(&anchors);
    let usable = anchors.has_radio || anchors.has_speech;
    super::record(
        &log,
        &format!(
            "game probe: anchors {resolved}/{total} (radio={}, speech={})",
            anchors.has_radio, anchors.has_speech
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
        format!("game probe: anchors {resolved}/{total} (radio={}, speech={})", anchors.has_radio, anchors.has_speech)
    } else {
        format!("game probe: no usable anchors ({resolved}/{total}) for this game build; audio fingerprint fallback")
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
    let mut last_radio = (0u32, 0u32);
    let mut last_speech = (0u32, 0u32);
    let mut last_logged = Instant::now() - Duration::from_secs(10);
    loop {
        if !crate::wanted::game_data_enabled() {
            publish(GameAudioSnapshot::default());
            thread::sleep(POLL_INTERVAL);
            continue;
        }
        let mut snapshot = GameAudioSnapshot {
            updated: Some(Instant::now()),
            ..GameAudioSnapshot::default()
        };
        if anchors.has_speech {
            snapshot.speeches = read_speeches(&mem, &anchors);
        }
        if anchors.has_radio {
            match read_radio(&mem, &anchors) {
                RadioProbe::Playing(state) => {
                    snapshot.radio = Some(state);
                    snapshot.radio_off = false;
                }
                RadioProbe::Off => {
                    snapshot.radio = None;
                    snapshot.radio_off = true;
                }
                RadioProbe::Unknown => {
                    snapshot.radio = None;
                    snapshot.radio_off = false;
                }
            }
        }
        if last_logged.elapsed() >= Duration::from_secs(2) {
            if let Some(radio) = &snapshot.radio {
                let key = (radio.entry_hash, radio.stream_hash);
                if key != last_radio {
                    last_radio = key;
                    last_logged = Instant::now();
                    super::record(
                        &log,
                        &format!(
                            "game probe: radio entry=0x{:08X} stream=0x{:08X} pos={:.2}s/{:.2}s",
                            radio.entry_hash, radio.stream_hash, radio.position, radio.duration
                        ),
                    );
                }
            } else {
                last_radio = (0, 0);
            }
            if let Some(speech) = snapshot
                .speeches
                .iter()
                .max_by(|left, right| left.elapsed.total_cmp(&right.elapsed))
            {
                let key = (speech.container, speech.wave);
                if key != last_speech {
                    last_speech = key;
                    last_logged = Instant::now();
                    super::record(
                        &log,
                        &format!(
                            "game probe: speech container=0x{:08X} wave=0x{:08X} elapsed={:.2}s ({} active)",
                            speech.container,
                            speech.wave,
                            speech.elapsed,
                            snapshot.speeches.len()
                        ),
                    );
                }
            } else {
                last_speech = (0, 0);
            }
        }
        publish(snapshot);
        thread::sleep(POLL_INTERVAL);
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
}
