//! 可选的游戏数据探针：通过 ViceHook 的导出读取游戏状态。
//!
//! HearClear 默认完全靠音频指纹工作。用户在设置里打开「读取游戏状态（ViceHook）」
//! 且本机装了 ViceHook 时，这里注册一个脚本回调，在游戏的脚本线程上读取通缉星级，
//! 写进 `wanted` 供警情卡使用。ViceHook 不存在、版本太旧或读不到时只记一行日志，
//! 其余行为不受影响。

use std::{
    collections::HashMap,
    ffi::{c_char, c_void, CString},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::HMODULE,
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

/// `PLAYER::PLAYER_PED_ID`（1.0.2.1 NativeDB 的 64 位 hash）。
const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
/// `PLAYER::GET_PLAYER_WANTED_LEVEL`：参数是 ped 实体句柄，返回 0..=6。
const GET_PLAYER_WANTED_LEVEL: u64 = 0xF674_0262_543A_CD06;
/// `LAW::GET_WANTED_SCORE`：参数是玩家序号（0），返回当前通缉分数。案发后
/// 星级还没涨上去（或正在躲避追捕）时它已经 > 0，参考实现据此把玩家当作
/// 正在被通缉，不把刚发生案件时的第一条警频当成无关的环境警情滤掉。
const GET_WANTED_SCORE: u64 = 0xB7E0_9B74_22A0_29FE;
/// `PED::GET_PED_NEARBY_PEDS`：把附近 ped 写进第二个指针参数指向的脚本数组。
const GET_PED_NEARBY_PEDS: u64 = 0x8173_B594_DC07_0A03;
/// `ENTITY::GET_ENTITY_COORDS`：参数是实体和 `alive`，返回 Vector3。
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;

type ScriptMain = unsafe extern "system" fn();
type ScriptRegister = unsafe extern "system" fn(HMODULE, Option<ScriptMain>);
type ScriptWait = unsafe extern "system" fn(u32);
type NativeInit = unsafe extern "system" fn(u64);
type NativePush64 = unsafe extern "system" fn(u64);
type NativeCall = unsafe extern "system" fn() -> *const u64;
type NativeExists = unsafe extern "system" fn(u64) -> i32;
type GetHookVersion = unsafe extern "system" fn() -> u32;
type GetGameBuildName = unsafe extern "system" fn(*mut u8, i32) -> i32;
type MemRead = unsafe extern "system" fn(*const c_void, *mut c_void, usize) -> i32;
type PatternFind = unsafe extern "system" fn(*const i8, *mut i32) -> *mut c_void;
type GetGameImage = unsafe extern "system" fn(*mut usize) -> *mut c_void;
/// ViceHook 游戏状态 / 剧情流 / 事件总线（全部 0.12+，gameState 0.32+）。
type GameStateFn = unsafe extern "system" fn(*mut u32) -> u32;
type GameInViewFn = unsafe extern "system" fn() -> i32;
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct VhFlow {
    pub(super) running: i32,
    pub(super) ticking: i32,
    pub(super) busy: i32,
    pub(super) active_nodes: i32,
}
type GetFlowStateFn = unsafe extern "system" fn(*mut VhFlow) -> i32;
type VhEventHandler = unsafe extern "system" fn(*const c_char, *const c_char, *mut c_void);
type EventSubscribeFn =
    unsafe extern "system" fn(HMODULE, *const c_char, VhEventHandler, *mut c_void) -> i32;
/// ViceHook 0.20+ 的游戏字段接口（`gameFieldGet` 仅脚本线程可读，`gameFieldInfo`
/// 任意线程可问这版构建有没有这个字段）。
type GameFieldGet = unsafe extern "system" fn(Entity, *const c_char, *mut f64) -> i32;
type GameFieldInfo = unsafe extern "system" fn(*const c_char, *mut c_char, i32) -> i32;

/// ViceHook 的 `Entity`：不透明的 16 字节句柄；世界字段传全 0（`Entity{}`）。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Entity {
    a: u64,
    b: u64,
}

/// ViceHook 的内存/特征扫描接口（0.12+），供游戏音频探针只读轮询使用。
#[derive(Clone, Copy)]
pub(crate) struct MemoryApi {
    pub mem_read: MemRead,
    pub pattern_find: PatternFind,
    pub game_base: usize,
    pub image_size: usize,
}

static MEMORY: OnceLock<MemoryApi> = OnceLock::new();

pub(crate) fn memory_api() -> Option<MemoryApi> {
    MEMORY.get().copied()
}

#[derive(Clone, Copy)]
struct Api {
    wait: ScriptWait,
    native_init: NativeInit,
    native_push: NativePush64,
    native_call: NativeCall,
    native_exists: NativeExists,
    /// ViceHook 0.20+ 的 `gameFieldGet`（读 `police.heat_tier` 用；旧版没有）。
    game_field_get: Option<GameFieldGet>,
    /// 插件模块句柄（订阅事件用）。
    module: HMODULE,
    game_state: Option<GameStateFn>,
    game_in_view: Option<GameInViewFn>,
    get_flow_state: Option<GetFlowStateFn>,
    event_subscribe: Option<EventSubscribeFn>,
}

/// 事件处理回调留下的边沿（序号递增，每个频道线程自己记上次看到的序号）：
/// `player_died` / `player_spawned` / `save_done` 让各频道立刻清场（硬重置），
/// `entered_vehicle` / `left_vehicle` 让电台/音乐清掉上一段（软重置）。
static EVENT_RESET_SEQ: AtomicU64 = AtomicU64::new(0);
static EVENT_RESET_CODE: AtomicU8 = AtomicU8::new(0);
static EVENT_VEHICLE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 事件重置的原因码。
pub(super) const RESET_PLAYER_DIED: u8 = 1;
pub(super) const RESET_PLAYER_SPAWNED: u8 = 2;
pub(super) const RESET_SAVE_DONE: u8 = 3;

/// 最近一次需要硬重置的事件 `(序号, 原因码)`；原因码 1 = died，2 = spawned，3 = save_done。
pub(super) fn event_reset() -> (u64, u8) {
    (
        EVENT_RESET_SEQ.load(Ordering::Relaxed),
        EVENT_RESET_CODE.load(Ordering::Relaxed),
    )
}

pub(super) fn reset_reason_name(code: u8) -> &'static str {
    match code {
        RESET_PLAYER_DIED => "player_died",
        RESET_PLAYER_SPAWNED => "player_spawned",
        RESET_SAVE_DONE => "save_done",
        _ => "event",
    }
}

/// 这个事件要不要把屏幕上的字幕和警情卡一起抹掉。
///
/// 存档（`save_done`）只是游戏写了一次盘：音频没断、警情事实也没过期。
/// 游戏每隔一两分钟就会自动存一次档，硬重置会让正在播的电台 / 警频字幕和
/// 警情卡凭空消失——4.41 日志里 120 次存档重置就是这么来的。只有死亡 /
/// 重生（真正的场景切换）才清。
pub(super) fn reset_clears_display(code: u8) -> bool {
    code != RESET_SAVE_DONE
}

/// 上下车事件序号（软重置电台/音乐）。
pub(super) fn vehicle_event_seq() -> u64 {
    EVENT_VEHICLE_SEQ.load(Ordering::Relaxed)
}

fn push_reset_event(code: u8) {
    EVENT_RESET_CODE.store(code, Ordering::Relaxed);
    EVENT_RESET_SEQ.fetch_add(1, Ordering::Relaxed);
}

/// 从事件 JSON 里读一个整数键（`"level":2`），不依赖 serde 兼容畸形输入。
fn json_int(text: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let bytes = rest.as_bytes();
    let mut index = 0usize;
    let negative = bytes.first() == Some(&b'-');
    if negative {
        index = 1;
    }
    let digits_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == digits_start {
        return None;
    }
    let value: i64 = rest[digits_start..index].parse().ok()?;
    Some(if negative { -value } else { value })
}

unsafe extern "system" fn on_vice_event(name: *const c_char, json: *const c_char, _ctx: *mut c_void) {
    if name.is_null() {
        return;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(name) }
        .to_str()
        .unwrap_or("");
    let json = if json.is_null() {
        ""
    } else {
        unsafe { std::ffi::CStr::from_ptr(json) }
            .to_str()
            .unwrap_or("")
    };
    match name {
        "wanted_changed" => {
            if let Some(level) = json_int(json, "level").filter(|level| (0..=6).contains(level)) {
                crate::wanted::set_player_stars(Some(level as u8));
            }
        }
        "player_died" => push_reset_event(1),
        "player_spawned" => push_reset_event(2),
        "save_done" => push_reset_event(3),
        "entered_vehicle" | "left_vehicle" => {
            EVENT_VEHICLE_SEQ.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// 探针线程读 ViceHook 的 `gameState` / `gameInView`（任意线程可调）。
/// 返回 `(state bits, in_view)`；接口缺失时返回 `(0, true)`（不挂起）。
pub(super) fn poll_game_state() -> (u32, bool) {
    let Some(api) = API.get() else {
        return (0, true);
    };
    let state = match api.game_state {
        Some(function) => {
            let mut known = 0u32;
            unsafe { function(&mut known) }
        }
        None => 0,
    };
    let in_view = match api.game_in_view {
        Some(function) => (unsafe { function() }) != 0,
        None => true,
    };
    (state, in_view)
}

/// 剧情流状态（`getFlowState`；1.0.2.1 可用，调用会扫内存，别太频繁）。
pub(super) fn poll_flow_state() -> Option<VhFlow> {
    let api = API.get()?;
    let function = api.get_flow_state?;
    let mut flow = VhFlow::default();
    (unsafe { function(&mut flow) } != 0).then_some(flow)
}

/// ViceHook 状态位（`VH_STATE_*`）：暂停 / 加载 / 过场 / 死亡等应该挂起字幕的状态。
const VH_STATE_LOADING: u32 = 1;
const VH_STATE_FADED_OUT: u32 = 2;
const VH_STATE_FADING: u32 = 4;
const VH_STATE_PAUSE_MENU: u32 = 16;
const VH_STATE_PAUSED: u32 = 32;
const VH_STATE_SWITCHING: u32 = 64;
const VH_STATE_CUTSCENE: u32 = 128;
const VH_STATE_DEAD: u32 = 256;
const VH_STATE_NOT_READY: u32 = 0x8000_0000;
/// 软挂起（暂停 / 过场 / 褪色）：清当前字幕与锁，保留警情事实。
const SUSPEND_SOFT: u32 =
    VH_STATE_FADED_OUT | VH_STATE_FADING | VH_STATE_PAUSE_MENU | VH_STATE_PAUSED | VH_STATE_CUTSCENE;
/// 硬挂起（加载 / 死亡 / 未就绪 / 切角）：连警情事实一起清。
const SUSPEND_HARD: u32 = VH_STATE_LOADING | VH_STATE_SWITCHING | VH_STATE_DEAD | VH_STATE_NOT_READY;

/// 当前状态该不该挂起字幕；硬挂起时 `hard = true`。
pub(super) fn state_suspends(state: u32) -> Option<bool> {
    if state & SUSPEND_HARD != 0 {
        Some(true)
    } else if state & SUSPEND_SOFT != 0 {
        Some(false)
    } else {
        None
    }
}

static API: OnceLock<Api> = OnceLock::new();

/// 脚本线程解析出的附近 ped 列表（按距离从近到远）。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NearbyPed {
    pub a: u64,
    pub b: u64,
    pub distance: f32,
    /// ped 句柄折成的稳定身份：同一局里不变，用来给路人编号。
    pub speaker: u32,
}

/// 把 ped 句柄（两个 u64）折成一个非零的 u32 身份。
fn speaker_key(a: u64, b: u64) -> u32 {
    let folded = (a as u32)
        ^ ((a >> 32) as u32)
        ^ (b as u32).rotate_left(13)
        ^ ((b >> 32) as u32).rotate_left(7);
    if folded == 0 { 1 } else { folded }
}

#[derive(Default)]
struct NearbyState {
    /// 这一轮脚本线程是否成功调用了 GET_PED_NEARBY_PEDS；false 时探针退回活动语音池。
    ready: bool,
    peds: Vec<NearbyPed>,
}

static NEARBY: OnceLock<Mutex<NearbyState>> = OnceLock::new();

/// 探针线程读取脚本线程最近一次记录的附近 ped；第二个值表示 per-ped 路径是否可用。
pub(crate) fn nearby_peds() -> (bool, Vec<NearbyPed>) {
    let slot = NEARBY.get_or_init(|| Mutex::new(NearbyState::default()));
    match slot.lock() {
        Ok(guard) => (guard.ready, guard.peds.clone()),
        Err(_) => (false, Vec::new()),
    }
}

fn publish_nearby(ready: bool, peds: Vec<NearbyPed>) {
    let slot = NEARBY.get_or_init(|| Mutex::new(NearbyState::default()));
    if let Ok(mut guard) = slot.lock() {
        guard.ready = ready;
        guard.peds = peds;
    }
}

fn read_game_bytes(addr: usize, out: &mut [u8]) -> bool {
    let Some(api) = MEMORY.get() else {
        return false;
    };
    addr >= 0x1_0000_0000
        && !out.is_empty()
        && unsafe {
            (api.mem_read)(addr as *const c_void, out.as_mut_ptr().cast(), out.len())
        } != 0
}

fn read_game_u64(addr: usize) -> Option<u64> {
    let mut bytes = [0u8; 8];
    read_game_bytes(addr, &mut bytes).then(|| u64::from_le_bytes(bytes))
}

fn read_game_vec3(addr: usize) -> Option<[f32; 3]> {
    let mut bytes = [0u8; 12];
    if !read_game_bytes(addr, &mut bytes) {
        return None;
    }
    Some([
        f32::from_le_bytes(bytes[0..4].try_into().ok()?),
        f32::from_le_bytes(bytes[4..8].try_into().ok()?),
        f32::from_le_bytes(bytes[8..12].try_into().ok()?),
    ])
}

unsafe fn invoke_native(api: &Api, hash: u64, cells: &[u64]) -> *const u64 {
    unsafe { (api.native_init)(hash) };
    for &cell in cells {
        unsafe { (api.native_push)(cell) };
    }
    unsafe { (api.native_call)() }
}

/// 这个 native 在本进程里存不存在：结果不会变（ViceHook 的 native 表加载后固定），
/// 缓存起来。脚本线程每 250 ms 的轮询里，`GET_ENTITY_COORDS`（每个附近 ped）、
/// 站台表的三个 native、`GET_WANTED_SCORE` 等都会被反复问到。
fn native_available(api: &Api, hash: u64) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<u64, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(&known) = guard.get(&hash) {
            return known;
        }
    }
    let exists = unsafe { (api.native_exists)(hash) } != 0;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(hash, exists);
    }
    exists
}

fn entity_coords(api: &Api, ped: (u64, u64)) -> Option<[f32; 3]> {
    if !native_available(api, GET_ENTITY_COORDS) {
        return None;
    }
    let result = unsafe { invoke_native(api, GET_ENTITY_COORDS, &[ped.0, ped.1, 1]) };
    if result.is_null() {
        return None;
    }
    read_game_vec3(result as usize)
}

/// 在脚本线程上取玩家附近的路人（按距离排序，最多 8 个）。
///
/// 和参考实现一致地用 `GET_PED_NEARBY_PEDS` 取附近的 ped 句柄，再用
/// `GET_ENTITY_COORDS` 算距离；原生不可用或没有玩家时返回 `None`，
/// 探针会退回活动语音池。
fn collect_nearby_peds(api: &Api) -> Option<Vec<NearbyPed>> {
    if !native_available(api, PLAYER_PED_ID) || !native_available(api, GET_PED_NEARBY_PEDS) {
        return None;
    }
    let ped_ptr = unsafe { invoke_native(api, PLAYER_PED_ID, &[]) };
    if ped_ptr.is_null() {
        return None;
    }
    let (player_a, player_b) = unsafe { (*ped_ptr, *ped_ptr.add(1)) };
    if player_a == 0 && player_b == 0 {
        return None;
    }
    let mut result = [0u64; 6];
    unsafe {
        invoke_native(
            api,
            GET_PED_NEARBY_PEDS,
            &[
                player_a,
                player_b,
                result.as_mut_ptr() as u64,
                u64::MAX, // -1: ignore
            ],
        );
    }
    let array = result[0] as usize;
    if array < 0x1_0000_0000 {
        return None;
    }
    let count = read_game_u64(array + 0x10).unwrap_or(0).min(16) as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let player_pos = entity_coords(api, (player_a, player_b));
    let mut peds = Vec::with_capacity(count);
    for index in 0..count {
        let base = array + 0x28 + index * 16;
        let (Some(a), Some(b)) = (read_game_u64(base), read_game_u64(base + 8)) else {
            continue;
        };
        if (a == 0 && b == 0) || (a == player_a && b == player_b) {
            continue;
        }
        let distance = match (player_pos, entity_coords(api, (a, b))) {
            (Some(player), Some(pos)) => {
                let (dx, dy, dz) = (
                    f64::from(pos[0]) - f64::from(player[0]),
                    f64::from(pos[1]) - f64::from(player[1]),
                    f64::from(pos[2]) - f64::from(player[2]),
                );
                (dx * dx + dy * dy + dz * dz).sqrt() as f32
            }
            // 坐标取不到时放到最后，但仍比“忽略”好，保留在兜底顺序里。
            _ => f32::MAX,
        };
        peds.push(NearbyPed {
            a,
            b,
            distance,
            speaker: speaker_key(a, b),
        });
    }
    peds.sort_by(|left, right| left.distance.total_cmp(&right.distance));
    peds.truncate(8);
    Some(peds)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn export<T: Copy>(module: HMODULE, name: &str) -> Option<T> {
    let name = format!("{name}\0");
    let proc = unsafe { GetProcAddress(module, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy::<_, T>(&proc) })
}

/// 引擎侧通缉读数的辅助函数地址（游戏数据探针解析锚点后写入；读不到保持 0）。
static RESOLVE_PED_HANDLE: AtomicUsize = AtomicUsize::new(0);
static PED_WANTED_LEVEL: AtomicUsize = AtomicUsize::new(0);
static PED_WANTED_OBJECT: AtomicUsize = AtomicUsize::new(0);
static WANTED_LEVEL_OFFSET: AtomicUsize = AtomicUsize::new(0);
/// 上一次读到的有效星级：所有读数都不可用时沿用它（参考实现 `last_wanted_level`）。
static LAST_WANTED: AtomicI32 = AtomicI32::new(-1);
/// 上一拍是否处于追捕中：消星之后警情分数还在时，靠它把追捕状态延续下去。
static PURSUIT_SEEN: AtomicBool = AtomicBool::new(false);
/// 玩家 `CPed*`（脚本线程解析后写，探针线程读警频接收器用）；0 = 还没解析到。
static PLAYER_OBJECT: AtomicUsize = AtomicUsize::new(0);

/// 探针线程取玩家 `CPed*`（警频接收器判定里的所乘车辆 / 监听归属要用）。
pub(super) fn player_object() -> usize {
    PLAYER_OBJECT.load(Ordering::Relaxed)
}

pub(super) fn set_wanted_helpers(
    resolve_ped: Option<usize>,
    ped_wanted_level: Option<usize>,
    ped_wanted_object: Option<usize>,
    wanted_offset: Option<usize>,
) {
    RESOLVE_PED_HANDLE.store(resolve_ped.unwrap_or(0), Ordering::Relaxed);
    PED_WANTED_LEVEL.store(ped_wanted_level.unwrap_or(0), Ordering::Relaxed);
    PED_WANTED_OBJECT.store(ped_wanted_object.unwrap_or(0), Ordering::Relaxed);
    WANTED_LEVEL_OFFSET.store(wanted_offset.unwrap_or(0), Ordering::Relaxed);
}

/// 玩家 ped 的句柄两段（`PLAYER_PED_ID`）。
unsafe fn player_ped(api: &Api) -> Option<(u64, u64)> {
    if !native_available(api, PLAYER_PED_ID) {
        return None;
    }
    let ped = unsafe { invoke_native(api, PLAYER_PED_ID, &[]) };
    if ped.is_null() {
        return None;
    }
    let (a, b) = unsafe { (*ped, *ped.add(1)) };
    (a != 0 || b != 0).then_some((a, b))
}

/// 引擎函数 `GET_PED_WANTED_LEVEL(ped_ptr)`：比脚本 native 更早反映星级。
unsafe fn ped_wanted_level(ped_ptr: usize) -> Option<i32> {
    let address = PED_WANTED_LEVEL.load(Ordering::Relaxed);
    if address == 0 || ped_ptr == 0 {
        return None;
    }
    let function: unsafe extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(address) };
    Some(unsafe { function(ped_ptr) })
}

/// 引擎函数 `GET_PED_WANTED_OBJECT(ped_ptr)` 指到的通缉对象里的星级字段。
unsafe fn ped_wanted_object_level(ped_ptr: usize) -> Option<i32> {
    let address = PED_WANTED_OBJECT.load(Ordering::Relaxed);
    let offset = WANTED_LEVEL_OFFSET.load(Ordering::Relaxed);
    if address == 0 || offset == 0 || ped_ptr == 0 {
        return None;
    }
    let function: unsafe extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(address) };
    let object = unsafe { function(ped_ptr) };
    if object < 0x1_0000 {
        return None;
    }
    let addr = object.checked_add(offset)?;
    let mut bytes = [0u8; 4];
    read_game_bytes(addr, &mut bytes).then(|| i32::from_le_bytes(bytes))
}

/// 脚本 native `GET_PLAYER_WANTED_LEVEL(ped)`。
unsafe fn player_wanted_level_native(api: &Api, ped: (u64, u64)) -> Option<i32> {
    if !native_available(api, GET_PLAYER_WANTED_LEVEL) {
        return None;
    }
    let result = unsafe { invoke_native(api, GET_PLAYER_WANTED_LEVEL, &[ped.0, ped.1]) };
    if result.is_null() {
        return None;
    }
    Some(unsafe { *result } as i32)
}

/// 读一次通缉分数（`LAW::GET_WANTED_SCORE(0)`）。原生不可用或读不到返回 None。
unsafe fn read_wanted_score(api: &Api) -> Option<i32> {
    if !native_available(api, GET_WANTED_SCORE) {
        return None;
    }
    let result = unsafe { invoke_native(api, GET_WANTED_SCORE, &[0]) };
    if result.is_null() {
        return None;
    }
    Some(unsafe { *result } as i32)
}

/// 读一次通缉星级与「警情分数是否还在」。只在游戏脚本线程（ViceHook 的脚本
/// fiber）里调用。
///
/// 顺序参考上游 `scanner_player`：
/// 1. 引擎函数 `GET_PED_WANTED_LEVEL` / 通缉对象里的星级字段——案发后、
///    消星后的搜捕阶段都还能读到非零；
/// 2. 脚本 native `GET_PLAYER_WANTED_LEVEL`；
/// 3. 都不可用时沿用上一次有效星级。
///
/// 返回 `(星级, 是否处于 evasion, 警情分数原值, 残留热度原值)`。星级是屏幕上的
/// 星数（消星后就是 0）；警情分数（`LAW::GET_WANTED_SCORE`）和消星后残留热度
/// （ViceHook 游戏字段 `police.heat_tier`）大于 0 都算 evasion：案发后星级还没涨
/// 上来、或空心闪星 / 消星后搜寻阶段，即使直接读数是 0 也按 1 星处理（对齐上游
/// `scanner_player`），「星级归零」不等于「追捕结束」。
unsafe fn read_wanted(api: &Api) -> (Option<u8>, bool, Option<i32>, Option<i32>) {
    let score = unsafe { read_wanted_score(api) };
    let heat = unsafe { read_police_heat(api) }.map(|value| value.round() as i32);
    let evasion = score.is_some_and(|score| score > 0) || heat.is_some_and(|value| value > 0);

    let ped = unsafe { player_ped(api) };
    let resolve = RESOLVE_PED_HANDLE.load(Ordering::Relaxed);
    let ped_ptr = match ped {
        Some((ped_a, ped_b)) if resolve != 0 => {
            let function: unsafe extern "C" fn(*const [u64; 2]) -> *mut std::ffi::c_void =
                unsafe { std::mem::transmute(resolve) };
            let handle = [ped_a, ped_b];
            (unsafe { function(&handle as *const [u64; 2]) }) as usize
        }
        _ => 0,
    };
    // 探针线程读警频接收器要用玩家 CPed 指针。
    PLAYER_OBJECT.store(
        if ped_ptr >= 0x1_0000_0000 { ped_ptr } else { 0 },
        Ordering::Relaxed,
    );
    let reads = crate::wanted::WantedReads {
        direct: (ped_ptr >= 0x1_0000_0000)
            .then(|| unsafe { ped_wanted_level(ped_ptr) })
            .flatten(),
        object: (ped_ptr >= 0x1_0000_0000)
            .then(|| unsafe { ped_wanted_object_level(ped_ptr) })
            .flatten(),
        native: ped.and_then(|ped| unsafe { player_wanted_level_native(api, ped) }),
        evasion,
        last: match LAST_WANTED.load(Ordering::Relaxed) {
            level @ 0..=6 => Some(level),
            _ => None,
        },
    };
    let (stars, active_evasion) = crate::wanted::resolve_wanted_level(&reads);
    (stars, active_evasion, score, heat)
}

/// 读 `police.heat_tier`：消星之后还残留的热度（0–6，ViceHook 0.29.2 起的游戏
/// 字段）。只能在脚本线程读；ViceHook < 0.20 没有 `gameFieldGet`，或这版构建
/// 没有这个字段、读到无效值时返回 `None`。大于 0 时和警情分数一样算 evasion
/// （空心闪星 / 搜寻阶段），同时写进日志。
unsafe fn read_police_heat(api: &Api) -> Option<f64> {
    let get = api.game_field_get?;
    let name = b"police.heat_tier\0";
    let mut value = 0.0f64;
    let ok = unsafe { get(Entity::default(), name.as_ptr().cast(), &mut value) };
    (ok != 0 && value.is_finite() && (0.0..=6.0).contains(&value)).then_some(value)
}

/// 启动日志用：问 ViceHook 这版构建有没有 `police.heat_tier` 字段（`gameFieldInfo`，
/// 任意线程可调）。旧版没有 `gameFieldInfo` 时也写清楚。
fn heat_field_status(hook: HMODULE) -> String {
    let Some(info) = (unsafe { export::<GameFieldInfo>(hook, "gameFieldInfo") }) else {
        return "no gameFieldInfo export (ViceHook < 0.20)".to_owned();
    };
    let name = b"police.heat_tier\0";
    let mut text = [0u8; 160];
    let status = unsafe {
        info(
            name.as_ptr().cast(),
            text.as_mut_ptr().cast(),
            text.len() as i32,
        )
    };
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    let detail = String::from_utf8_lossy(&text[..end]).trim().to_owned();
    match status {
        1 if detail.is_empty() => "available".to_owned(),
        1 => format!("available ({detail})"),
        0 if detail.is_empty() => "unavailable in this build".to_owned(),
        0 => format!("unavailable in this build ({detail})"),
        other => format!("unknown (code {other}: {detail})"),
    }
}

/// 消星之后警频闸门还保持开启的时长。围捕、逃脱这些通报就在消星那几秒里播出来，
/// 而警情分数（`GET_WANTED_SCORE`）在实机上一次可能和星级同时归零，所以再兜一段
/// 固定时间，之后照常把无关的环境警情拦回去。
const POST_CLEAR_GRACE: Duration = Duration::from_secs(15);

// ---- 电台接收器表（所有收音机，不只是车里那台） ---------------------------

/// 站台表管理器的指针槽、vtable 校验值、数量与数组偏移（1.0.2.1）。
const STATION_TABLE_SLOT: usize = 0xab5cdf8;
const STATION_TABLE_VTABLE: usize = 0x61da110;
const STATION_COUNT_OFFSET: usize = 0x840;
const STATION_LIST_OFFSET: usize = 0x40;
const STATION_CONTROL_OFFSET: usize = 0x08;
const STATION_ASSET_OFFSET: usize = 0x360;
const STATION_ACTIVITY_OFFSET: usize = 0x638;
const ASSET_STATION_OFFSET: usize = 0x08;
/// 三个 native：当前曲目标识哈希、已播秒、总时长；参数都是站台序号。
/// （与 LeonidaCue 相同的 id，同为 1.0.2.1 构建。）
const NATIVE_STATION_TRACK: u64 = 0x82C1_2348_BE8E_F532;
const NATIVE_STATION_POSITION: u64 = 0x9F04_FC8D_DB7D_C4CA;
const NATIVE_STATION_DURATION: u64 = 0xBD16_1DCE_A282_7A85;

fn read_game_u32(addr: usize) -> Option<u32> {
    read_game_u64(addr).map(|value| value as u32)
}

/// 调一个只取一个返回值的 native；不可用、调用失败都返回 `None`。
unsafe fn native_u32(api: &Api, hash: u64, arg: u32) -> Option<u32> {
    if !native_available(api, hash) {
        return None;
    }
    let result = unsafe { invoke_native(api, hash, &[u64::from(arg)]) };
    (!result.is_null()).then(|| unsafe { *result as u32 })
}

/// 读游戏自己的电台接收器表：所有正在收电台的接收器（车里的电台、场景里的
/// 收音机、场所音响……），以及各自在放的曲目标识哈希、已播秒数、总时长。
///
/// 玩家电台槽位只覆盖车里那一台；场景里的收音机只能从这张表读。布局与自校验
/// 照 LeonidaCue（同为 1.0.2.1 构建）：管理器的 vtable 对不上就当作读不到，
/// 不猜。`Err(原因)` 会被诊断日志带到 `game probe: stations ... unavailable (...)`
/// 里，方便确认是偏移对不上还是表还没建好。
fn read_stations(api: &Api) -> Result<Vec<crate::game_identity::StationSlot>, String> {
    let Some(memory) = MEMORY.get() else {
        return Err("no memory api".to_owned());
    };
    let base = memory.game_base;
    let raw = read_game_u64(base + STATION_TABLE_SLOT);
    let mgr = raw.unwrap_or(0) as usize;
    if mgr < 0x1_0000_0000 {
        return Err(format!(
            "manager slot 0x{STATION_TABLE_SLOT:X} unreadable ({raw:?})"
        ));
    }
    let expected = (base + STATION_TABLE_VTABLE) as u64;
    let vtable = read_game_u64(mgr);
    if vtable != Some(expected) {
        return Err(format!(
            "vtable {vtable:?} != expected 0x{expected:X} (mgr=0x{mgr:X})"
        ));
    }
    // 数量是 32 位整数（LeonidaCue `rd(stations+0x840, U n)`）；紧跟着的 4 字节
    // 是别的字段（实机里读成 u64 会得到 0xd1f1dca0000008d 这种高 32 位带垃圾
    // 的值，低 32 位才是真数量）。按 u32 取。
    let count = read_game_u32(mgr + STATION_COUNT_OFFSET).unwrap_or(0) as usize;
    if count == 0 || count > 256 {
        return Err(format!("count={count}"));
    }
    // 同一站台可能挂着多台接收器（车里、场景里的音响），native 参数是站台序号，
    // 答案相同：一拍里一个站台只问一次，并且给每拍的站台查询数设个上限，
    // 免得表异常或接收器特别多时把游戏脚本线程拖住。
    const MAX_STATION_LOOKUPS: usize = 24;
    let mut queried: HashMap<u32, (u32, f64, f64)> = HashMap::new();
    let mut lookups = 0usize;
    let mut out = Vec::new();
    for index in 0..count {
        let Some(object) = read_game_u64(mgr + STATION_LIST_OFFSET + index * 8) else {
            continue;
        };
        let object = object as usize;
        if object < 0x1_0000_0000 {
            continue;
        }
        let Some(asset) = read_game_u64(object + STATION_ASSET_OFFSET) else {
            continue;
        };
        let asset = asset as usize;
        if asset < 0x1_0000_0000 {
            continue;
        }
        let Some(station) = read_game_u32(asset + ASSET_STATION_OFFSET) else {
            continue;
        };
        if station == 0 || station == u32::MAX {
            continue;
        }
        // 接收器活跃度：只有正在收的才去问 native（没在收的站台不用问）。
        let activity = read_game_u64(object + STATION_ACTIVITY_OFFSET)
            .map_or(0.0, |bits| f32::from_bits(bits as u32));
        if !(activity.is_finite() && activity > 0.0) {
            continue;
        }
        let control = read_game_u32(object + STATION_CONTROL_OFFSET).unwrap_or(0);
        let values = match queried.get(&station) {
            Some(&values) => values,
            None => {
                if lookups >= MAX_STATION_LOOKUPS {
                    continue;
                }
                lookups += 1;
                let track = unsafe { native_u32(api, NATIVE_STATION_TRACK, station) }.unwrap_or(0);
                let position = unsafe { native_u32(api, NATIVE_STATION_POSITION, station) }
                    .map(f32::from_bits)
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map_or(0.0, f64::from);
                let duration = unsafe { native_u32(api, NATIVE_STATION_DURATION, station) }
                    .map(f32::from_bits)
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .map_or(0.0, f64::from);
                let values = (track, position, duration);
                queried.insert(station, values);
                values
            }
        };
        let (track, position, duration) = values;
        out.push(crate::game_identity::StationSlot {
            control,
            station,
            activity,
            track,
            position,
            duration,
        });
    }
    Ok(out)
}

/// 由 ViceHook 在游戏脚本线程上每帧/延时调用；自身不阻塞、不做文件操作。
unsafe extern "system" fn script_main() {
    let Some(api) = API.get() else {
        return;
    };
    // 在脚本里订阅 ViceHook 事件总线（文档要求在脚本里订阅，不能在 DllMain）。
    if let Some(subscribe) = api.event_subscribe {
        for name in [
            "wanted_changed",
            "player_died",
            "player_spawned",
            "save_done",
            "entered_vehicle",
            "left_vehicle",
        ] {
            if let Ok(text) = CString::new(name) {
                unsafe {
                    subscribe(api.module, text.as_ptr(), on_vice_event, std::ptr::null_mut())
                };
            }
        }
    }
    // 上一拍的追捕状态与警情分数是否 > 0：用来抓「分数刚涨起来」和「刚消星」两个边沿。
    let mut pursuit_seen = PURSUIT_SEEN.load(Ordering::Relaxed);
    let mut score_previously_active = false;
    let mut last_wanted_at: Option<Instant> = None;
    // 站台表整表扫描（最多 256 项）按 500 ms 一次就够了，隔一拍读一次。
    let mut tick: u64 = 0;
    loop {
        if crate::wanted::game_data_enabled() {
            let (stars, evasion, score, heat) = unsafe { read_wanted(api) };
            if let Some(level) = stars {
                LAST_WANTED.store(i32::from(level), Ordering::Relaxed);
            }
            crate::wanted::set_player_stars(stars);
            crate::wanted::set_last_score(score);
            crate::wanted::set_heat_tier(heat);
            // 电台接收器表（所有收音机，包括场景里的那台）：给电台/音乐频道用。
            tick = tick.wrapping_add(1);
            if tick % 2 == 1 {
                match read_stations(api) {
                    Ok(slots) => {
                        crate::game_identity::publish_station_failure(None);
                        crate::game_identity::publish_stations(Some(slots));
                    }
                    Err(reason) => {
                        crate::game_identity::publish_stations(None);
                        crate::game_identity::publish_station_failure(Some(reason));
                    }
                }
            }
            // 追捕 = 有星级；或者警情分数刚涨起来（案发后星级还没涨上去，第一条
            // 警频就在这时候播）；或者追捕还在收尾（分数没掉 / 刚消星不到一段
            // 时间）——消星之后围捕、逃脱的通报还要显示。
            // 从来没有起过星、分数也没有新涨的人不算追捕，环境警情照旧不显示。
            let wanted = stars.is_some_and(|level| level >= 1);
            if wanted {
                last_wanted_at = Some(Instant::now());
            }
            let score_rose = evasion && !score_previously_active;
            score_previously_active = evasion;
            let grace = pursuit_seen
                && last_wanted_at.is_some_and(|at| at.elapsed() < POST_CLEAR_GRACE);
            let pursuit = wanted || score_rose || (evasion && pursuit_seen) || grace;
            pursuit_seen = pursuit;
            PURSUIT_SEEN.store(pursuit, Ordering::Relaxed);
            crate::wanted::set_pursuit_active(pursuit);
            match collect_nearby_peds(api) {
                Some(peds) => publish_nearby(true, peds),
                None => publish_nearby(false, Vec::new()),
            }
        } else {
            crate::wanted::set_player_stars(None);
            crate::wanted::set_last_score(None);
            crate::wanted::set_heat_tier(None);
            PLAYER_OBJECT.store(0, Ordering::Relaxed);
            crate::game_identity::publish_stations(None);
            crate::game_identity::publish_station_failure(None);
            crate::wanted::set_pursuit_active(false);
            PURSUIT_SEEN.store(false, Ordering::Relaxed);
            pursuit_seen = false;
            score_previously_active = false;
            last_wanted_at = None;
            publish_nearby(false, Vec::new());
        }
        // 250 ms 一次足够：星级变化是秒级事件，不必每帧调 native。
        unsafe { (api.wait)(250) };
    }
}

fn describe_version(version: u32) -> String {
    if version == 0 {
        "未知".to_owned()
    } else {
        format!("{}.{}.{}", version >> 16, (version >> 8) & 0xff, version & 0xff)
    }
}

fn game_build_name(module: HMODULE) -> String {
    let Some(get_build) = (unsafe { export::<GetGameBuildName>(module, "getGameBuildName") }) else {
        return "未知".to_owned();
    };
    let mut buffer = [0u8; 96];
    let written = unsafe { get_build(buffer.as_mut_ptr(), buffer.len() as i32) };
    if written <= 0 {
        return "未知".to_owned();
    }
    let length = (written as usize).min(buffer.len());
    String::from_utf8_lossy(&buffer[..length]).trim().to_owned()
}

/// 启动后台线程，等待 ViceHook 加载并注册脚本回调。找不到就安静退出。
pub fn start(log: &Path, module: HMODULE) {
    let log = log.to_path_buf();
    let _ = thread::Builder::new()
        .name("HearClear game data".into())
        .spawn(move || attach(&log, module));
}

fn attach(log: &Path, module: HMODULE) {
    let hook_name = wide("ViceHook.dll");
    let deadline = Instant::now() + Duration::from_secs(15);
    crate::game_data_state::set(
        crate::game_data_state::Probe::Waiting,
        "waiting for ViceHook.dll to be loaded",
    );
    let hook = loop {
        let found = unsafe { GetModuleHandleW(hook_name.as_ptr()) };
        if found != 0 {
            break Some(found);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(200));
    };
    let Some(hook) = hook else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::NotLoaded,
            "ViceHook.dll was not loaded within 15 s (the file may sit in the folder while the mod loader never loaded it)",
        );
        super::record(
            log,
            "game data: ViceHook.dll not loaded; wanted stars stay unavailable",
        );
        return;
    };
    let Some(register) = (unsafe { export::<ScriptRegister>(hook, "scriptRegister") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: scriptRegister (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but scriptRegister is missing");
        return;
    };
    let Some(wait) = (unsafe { export::<ScriptWait>(hook, "scriptWait") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: scriptWait (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but scriptWait is missing");
        return;
    };
    let Some(native_init) = (unsafe { export::<NativeInit>(hook, "nativeInit") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: nativeInit (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but nativeInit is missing");
        return;
    };
    let Some(native_push) = (unsafe { export::<NativePush64>(hook, "nativePush64") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: nativePush64 (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but nativePush64 is missing");
        return;
    };
    let Some(native_call) = (unsafe { export::<NativeCall>(hook, "nativeCall") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: nativeCall (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but nativeCall is missing");
        return;
    };
    let Some(native_exists) = (unsafe { export::<NativeExists>(hook, "nativeExists") }) else {
        crate::game_data_state::set(
            crate::game_data_state::Probe::Incompatible,
            "missing export: nativeExists (version too old or trimmed)",
        );
        super::record(log, "game data: ViceHook found but nativeExists is missing");
        return;
    };
    let api = Api {
        wait,
        native_init,
        native_push,
        native_call,
        native_exists,
        // ViceHook 0.20+ 的游戏字段接口；旧版没有就只读不到 heat_tier，其余照常。
        game_field_get: unsafe { export::<GameFieldGet>(hook, "gameFieldGet") },
        module,
        game_state: unsafe { export::<GameStateFn>(hook, "gameState") },
        game_in_view: unsafe { export::<GameInViewFn>(hook, "gameInView") },
        get_flow_state: unsafe { export::<GetFlowStateFn>(hook, "getFlowState") },
        event_subscribe: unsafe { export::<EventSubscribeFn>(hook, "eventSubscribe") },
    };
    if API.set(api).is_err() {
        return;
    }
    // ViceHook 在自己的线程里等兼容层把游戏映像映射进来，再扫 natives；这段
    // 时间里 getGameImage 可能还是空的、getGameBuildName 也还是空。等它把
    // 映像和版本认出来再继续，否则会记下「game build 未知」，探针也会在
    // ViceHook 还没准备好时就去解析锚点。
    if let Some(get_image) = unsafe { export::<GetGameImage>(hook, "getGameImage") } {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut size = 0usize;
            let base = unsafe { get_image(&mut size) } as usize;
            let named = game_build_name(hook) != "未知";
            if (base != 0 && size != 0 && named) || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    let hook_version = (unsafe { export::<GetHookVersion>(hook, "getHookVersion") })
        .map(|version| unsafe { version() })
        .unwrap_or(0);
    let build = game_build_name(hook);
    let heat_field = heat_field_status(hook);
    unsafe { register(module, Some(script_main)) };
    let memory = (|| {
        let mem_read = unsafe { export::<MemRead>(hook, "memRead") }?;
        let pattern_find = unsafe { export::<PatternFind>(hook, "patternFind") }?;
        let get_game_image = unsafe { export::<GetGameImage>(hook, "getGameImage") }?;
        let mut size = 0usize;
        let base = unsafe { get_game_image(&mut size) } as usize;
        (base != 0 && size != 0).then_some(MemoryApi {
            mem_read,
            pattern_find,
            game_base: base,
            image_size: size,
        })
    })();
    let probe = if let Some(memory) = memory {
        let _ = MEMORY.set(memory);
        super::game_audio::start(log);
        "audio probe started"
    } else {
        "memory exports unavailable (ViceHook 0.12+ needed for the audio probe)"
    };
    let switch = if crate::wanted::game_data_enabled() {
        "game_data switch on (game data will be used)"
    } else {
        "game_data switch off (game data will not be used)"
    };
    crate::game_data_state::set(
        crate::game_data_state::Probe::Attached,
        format!(
            "ViceHook {}; game build {build}; {probe}; {switch}; police.heat_tier: {heat_field}",
            describe_version(hook_version)
        ),
    );
    // 结构化信息：组件版本、游戏构建、逐条提示。设置程序直接读这些字段显示，
    // 不用再从上面那句英文说明里抠字符串。
    crate::game_data_state::merge_parts(&crate::game_data_state::ProbeParts {
        vicehook: Some(describe_version(hook_version)),
        game_build: Some(build.clone()),
        probe: None,
        notices: vec![crate::game_data_state::ProbeNotice {
            code: "police.heat_tier".to_owned(),
            detail: heat_field.clone(),
        }],
    });
    super::record(
        log,
        &format!(
            "game data: ViceHook {} detected (game {}); wanted stars script registered, {probe}; police.heat_tier field: {heat_field}; setting game_data controls both",
            describe_version(hook_version),
            build
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_formatted_as_major_minor_patch() {
        assert_eq!(describe_version(0x001F_0000), "0.31.0");
        assert_eq!(describe_version(0x0001_0203), "1.2.3");
        assert_eq!(describe_version(0), "未知");
    }

    #[test]
    fn wide_names_are_terminated() {
        let name = wide("ViceHook.dll");
        assert_eq!(name.last(), Some(&0));
        assert_eq!(name.len(), "ViceHook.dll".len() + 1);
    }
}
