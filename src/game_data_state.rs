//! 游戏内探针（ViceHook）的实际状态。
//!
//! 设置程序只能看见 `ViceHook.dll` 在不在目录里；真正决定游戏数据能不能用的
//! 是它有没有被加载进游戏进程、导出的函数齐不齐、游戏的版本对不对得上。
//! 插件在运行时把探针结果记在这里，状态文件 `hearclear-status.json` 再把它
//! 带给设置程序，于是「已安装」和「游戏里真的能用」在界面上能分开看。

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

/// 游戏里的 DLL 写的状态文件；设置程序也读它来看探针的验证结果。
pub const STATUS_FILE: &str = "hearclear-status.json";

/// 探针结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    /// 设置里没有打开「读取游戏状态」。
    Disabled,
    /// 正在等 ViceHook.dll 被加载进游戏。
    Waiting,
    /// 等了 15 秒仍没看到 ViceHook.dll 进到游戏进程。
    NotLoaded,
    /// 模块在，但缺少某个导出函数（版本太老或被裁剪）。
    Incompatible,
    /// 已经连上，探针可用。
    Attached,
}

impl Probe {
    pub fn label(self) -> &'static str {
        match self {
            Probe::Disabled => "未启用",
            Probe::Waiting => "等待加载",
            Probe::NotLoaded => "未加载",
            Probe::Incompatible => "不兼容",
            Probe::Attached => "已连接",
        }
    }

    fn code(self) -> u8 {
        match self {
            Probe::Disabled => 0,
            Probe::Waiting => 1,
            Probe::NotLoaded => 2,
            Probe::Incompatible => 3,
            Probe::Attached => 4,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Probe::Disabled,
            1 => Probe::Waiting,
            2 => Probe::NotLoaded,
            3 => Probe::Incompatible,
            4 => Probe::Attached,
            _ => return None,
        })
    }
}

/// 写进状态文件的内容。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameDataState {
    pub state: Probe,
    /// 人话说明：缺哪个导出、游戏版本是什么之类的。
    pub detail: String,
    /// 记录时刻（Unix 秒）；0 表示还没记录过。
    pub at: u64,
}

/// 还没记录过任何结果时的哨兵值。
const UNSET: u8 = u8::MAX;

static STATE: AtomicU8 = AtomicU8::new(UNSET);
static DETAIL: Mutex<String> = Mutex::new(String::new());
static AT: AtomicU64 = AtomicU64::new(0);

/// 记录一次探针结果。
pub fn set(state: Probe, detail: impl Into<String>) {
    STATE.store(state.code(), Ordering::Relaxed);
    if let Ok(mut slot) = DETAIL.lock() {
        *slot = detail.into();
    }
    AT.store(unix_now(), Ordering::Relaxed);
}

/// 只更新说明文字，保持当前状态不变。
///
/// 音频探针拿到锚点后会把结果（锚点几/几、是否可用）补进说明里，设置程序
/// 和 `hearclear-status.json` 才能看出「ViceHook 连上了，但音频探针没用」。
pub fn note(detail: impl Into<String>) {
    if let Ok(mut slot) = DETAIL.lock() {
        *slot = detail.into();
    }
    AT.store(unix_now(), Ordering::Relaxed);
}

/// 当前探针结果；这一局游戏还没记录过就是 `None`。
pub fn snapshot() -> Option<GameDataState> {
    let code = STATE.load(Ordering::Relaxed);
    if code == UNSET {
        return None;
    }
    let detail = DETAIL
        .lock()
        .map(|slot| slot.clone())
        .unwrap_or_default();
    Some(GameDataState {
        state: Probe::from_code(code)?,
        detail,
        at: AT.load(Ordering::Relaxed),
    })
}

/// 从状态文件里读出上一次游戏留下的探针结果。
///
/// 不判断游戏是否还在运行：关掉游戏以后这一行依然有用，用户能在设置界面
/// 看到「上次到底有没有真的加载上 ViceHook」以及那一刻的时间。
pub fn last_game_data(path: &Path) -> Option<GameDataState> {
    let text = std::fs::read_to_string(path).ok()?;
    let document: serde_json::Value = serde_json::from_str(&text).ok()?;
    let state = document.get("game_data")?.clone();
    serde_json::from_value(state).ok()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_codes_round_trip() {
        for probe in [
            Probe::Disabled,
            Probe::Waiting,
            Probe::NotLoaded,
            Probe::Incompatible,
            Probe::Attached,
        ] {
            assert_eq!(Probe::from_code(probe.code()), Some(probe));
            assert!(!probe.label().is_empty());
        }
        assert_eq!(Probe::from_code(UNSET), None);
    }

    #[test]
    fn a_status_file_without_the_field_yields_nothing() {
        let dir = std::env::temp_dir().join(format!("hc-game-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(STATUS_FILE);
        std::fs::write(&file, r#"{"channels":[]}"#).unwrap();
        assert!(last_game_data(&file).is_none());
        std::fs::write(
            &file,
            r#"{"game_data":{"state":"attached","detail":"ok","at":1700000000}}"#,
        )
        .unwrap();
        let state = last_game_data(&file).expect("读得到");
        assert_eq!(state.state, Probe::Attached);
        assert_eq!(state.detail, "ok");
        assert_eq!(state.at, 1_700_000_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_keeps_the_state_and_replaces_the_detail() {
        set(Probe::Attached, "base");
        note("base; game probe: anchors 3/10");
        let state = snapshot().expect("记录过");
        assert_eq!(state.state, Probe::Attached);
        assert_eq!(state.detail, "base; game probe: anchors 3/10");
    }

    #[test]
    fn a_recorded_state_carries_its_detail_and_time() {
        set(Probe::Attached, "已连接（游戏版本 1.0.2.1）");
        let state = snapshot().expect("记录过");
        assert_eq!(state.state, Probe::Attached);
        assert_eq!(state.detail, "已连接（游戏版本 1.0.2.1）");
        assert!(state.at > 0);
    }
}
