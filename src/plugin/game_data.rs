//! 可选的游戏数据探针：通过 ViceHook 的导出读取游戏状态。
//!
//! HearClear 默认完全靠音频指纹工作。用户在设置里打开「读取游戏状态（ViceHook）」
//! 且本机装了 ViceHook 时，这里注册一个脚本回调，在游戏的脚本线程上读取通缉星级，
//! 写进 `wanted` 供警情卡使用。ViceHook 不存在、版本太旧或读不到时只记一行日志，
//! 其余行为不受影响。

use std::{
    ffi::c_void,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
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

fn entity_coords(api: &Api, ped: (u64, u64)) -> Option<[f32; 3]> {
    if unsafe { (api.native_exists)(GET_ENTITY_COORDS) } == 0 {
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
    if unsafe { (api.native_exists)(PLAYER_PED_ID) } == 0
        || unsafe { (api.native_exists)(GET_PED_NEARBY_PEDS) } == 0
    {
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
    if unsafe { (api.native_exists)(PLAYER_PED_ID) } == 0 {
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
    if unsafe { (api.native_exists)(GET_PLAYER_WANTED_LEVEL) } == 0 {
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
    if unsafe { (api.native_exists)(GET_WANTED_SCORE) } == 0 {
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
/// 返回 `(星级, 警情分数是否还在, 分数原值)`。星级是屏幕上的星数（消星后就是 0）；
/// 警情分数（`LAW::GET_WANTED_SCORE`）在案发后、星级还没涨上去时就已经 > 0，
/// 消星之后也可能还留一阵——围捕、逃脱通报就在那段时间里播出来，所以
/// 「星级归零」不等于「追捕结束」。
unsafe fn read_wanted(api: &Api) -> (Option<u8>, bool, Option<i32>) {
    let score = unsafe { read_wanted_score(api) };
    let evasion = score.is_some_and(|score| score > 0);
    let ped = unsafe { player_ped(api) };
    let mut direct_zero = false;
    let mut object_zero = false;
    if let Some((ped_a, ped_b)) = ped {
        let resolve = RESOLVE_PED_HANDLE.load(Ordering::Relaxed);
        let ped_ptr = if resolve != 0 {
            let function: unsafe extern "C" fn(*const [u64; 2]) -> *mut std::ffi::c_void =
                unsafe { std::mem::transmute(resolve) };
            let handle = [ped_a, ped_b];
            let resolved = unsafe { function(&handle as *const [u64; 2]) };
            resolved as usize
        } else {
            0
        };
        if ped_ptr >= 0x1_0000_0000 {
            if let Some(level) = unsafe { ped_wanted_level(ped_ptr) } {
                if (1..=6).contains(&level) {
                    return (Some(level as u8), false, score);
                }
                direct_zero = level == 0;
            }
            if let Some(level) = unsafe { ped_wanted_object_level(ped_ptr) } {
                if (1..=6).contains(&level) {
                    return (Some(level as u8), false, score);
                }
                object_zero = level == 0;
            }
        }
    }
    let native = ped.and_then(|ped| unsafe { player_wanted_level_native(api, ped) });
    if let Some(level) = native.filter(|level| (0..=6).contains(level)) {
        if level > 0 {
            return (Some(level as u8), false, score);
        }
        return (Some(0), evasion, score);
    }
    if evasion {
        return (Some(0), true, score);
    }
    if object_zero || direct_zero {
        return (Some(0), false, score);
    }
    match LAST_WANTED.load(Ordering::Relaxed) {
        level @ 0..=6 => (Some(level as u8), false, score),
        _ => (None, false, score),
    }
}

/// 消星之后警频闸门还保持开启的时长。围捕、逃脱这些通报就在消星那几秒里播出来，
/// 而警情分数（`GET_WANTED_SCORE`）在实机上一次可能和星级同时归零，所以再兜一段
/// 固定时间，之后照常把无关的环境警情拦回去。
const POST_CLEAR_GRACE: Duration = Duration::from_secs(15);

/// 由 ViceHook 在游戏脚本线程上每帧/延时调用；自身不阻塞、不做文件操作。
unsafe extern "system" fn script_main() {
    let Some(api) = API.get() else {
        return;
    };
    // 上一拍的追捕状态与警情分数是否 > 0：用来抓「分数刚涨起来」和「刚消星」两个边沿。
    let mut pursuit_seen = PURSUIT_SEEN.load(Ordering::Relaxed);
    let mut score_previously_active = false;
    let mut last_wanted_at: Option<Instant> = None;
    loop {
        if crate::wanted::game_data_enabled() {
            let (stars, evasion, score) = unsafe { read_wanted(api) };
            if let Some(level) = stars {
                LAST_WANTED.store(i32::from(level), Ordering::Relaxed);
            }
            crate::wanted::set_player_stars(stars);
            crate::wanted::set_last_score(score);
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
            "ViceHook {}; game build {build}; {probe}; {switch}",
            describe_version(hook_version)
        ),
    );
    super::record(
        log,
        &format!(
            "game data: ViceHook {} detected (game {}); wanted stars script registered, {probe}; setting game_data controls both",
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
