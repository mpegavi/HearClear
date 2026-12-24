//! 可选的游戏数据探针：通过 ViceHook 的导出读取游戏状态。
//!
//! HearClear 默认完全靠音频指纹工作。用户在设置里打开「读取游戏状态（ViceHook）」
//! 且本机装了 ViceHook 时，这里注册一个脚本回调，在游戏的脚本线程上读取通缉星级，
//! 写进 `wanted` 供警情卡使用。ViceHook 不存在、版本太旧或读不到时只记一行日志，
//! 其余行为不受影响。

use std::{
    ffi::c_void,
    path::Path,
    sync::OnceLock,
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

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn export<T: Copy>(module: HMODULE, name: &str) -> Option<T> {
    let name = format!("{name}\0");
    let proc = unsafe { GetProcAddress(module, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy::<_, T>(&proc) })
}

/// 读一次通缉星级。只在游戏脚本线程（ViceHook 的脚本 fiber）里调用。
unsafe fn read_wanted(api: &Api) -> Option<u8> {
    if unsafe { (api.native_exists)(PLAYER_PED_ID) } == 0
        || unsafe { (api.native_exists)(GET_PLAYER_WANTED_LEVEL) } == 0
    {
        return None;
    }
    unsafe { (api.native_init)(PLAYER_PED_ID) };
    let ped = unsafe { (api.native_call)() };
    if ped.is_null() {
        return None;
    }
    let ped_a = unsafe { *ped };
    let ped_b = unsafe { *ped.add(1) };
    if ped_a == 0 && ped_b == 0 {
        return None;
    }
    unsafe { (api.native_init)(GET_PLAYER_WANTED_LEVEL) };
    unsafe { (api.native_push)(ped_a) };
    unsafe { (api.native_push)(ped_b) };
    let result = unsafe { (api.native_call)() };
    if result.is_null() {
        return None;
    }
    let level = unsafe { *result } as i32;
    (0..=6).contains(&level).then_some(level as u8)
}

/// 由 ViceHook 在游戏脚本线程上每帧/延时调用；自身不阻塞、不做文件操作。
unsafe extern "system" fn script_main() {
    let Some(api) = API.get() else {
        return;
    };
    loop {
        if crate::wanted::game_data_enabled() {
            let stars = unsafe { read_wanted(api) };
            crate::wanted::set_player_stars(stars);
        } else {
            crate::wanted::set_player_stars(None);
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
        super::record(
            log,
            "game data: ViceHook.dll not loaded; wanted stars stay unavailable",
        );
        return;
    };
    let Some(register) = (unsafe { export::<ScriptRegister>(hook, "scriptRegister") }) else {
        super::record(log, "game data: ViceHook found but scriptRegister is missing");
        return;
    };
    let Some(wait) = (unsafe { export::<ScriptWait>(hook, "scriptWait") }) else {
        super::record(log, "game data: ViceHook found but scriptWait is missing");
        return;
    };
    let Some(native_init) = (unsafe { export::<NativeInit>(hook, "nativeInit") }) else {
        super::record(log, "game data: ViceHook found but nativeInit is missing");
        return;
    };
    let Some(native_push) = (unsafe { export::<NativePush64>(hook, "nativePush64") }) else {
        super::record(log, "game data: ViceHook found but nativePush64 is missing");
        return;
    };
    let Some(native_call) = (unsafe { export::<NativeCall>(hook, "nativeCall") }) else {
        super::record(log, "game data: ViceHook found but nativeCall is missing");
        return;
    };
    let Some(native_exists) = (unsafe { export::<NativeExists>(hook, "nativeExists") }) else {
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
