//! Share the running DLL's channel states with the separate settings process.

use crate::{
    radio::{resource_present, Channel},
    Channels, Result,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::{
    fs,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, STILL_ACTIVE},
    System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

use crate::game_data_state::STATUS_FILE;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChannelStatus {
    #[default]
    Loading,
    Missing,
    Installed,
    Ready,
    Failed,
    Disabled,
}

impl ChannelStatus {
    pub fn inspect(root: &Path, channel: Channel) -> Self {
        match resource_present(root, channel) {
            Ok(true) => Self::Installed,
            Ok(false) => Self::Missing,
            Err(_) => Self::Failed,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Loading => "正在加载",
            Self::Missing => "未安装",
            Self::Installed => "已安装 · 待加载",
            Self::Ready => "已加载",
            Self::Failed => "加载失败",
            Self::Disabled => "识别已停用",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HudStatus {
    pub master_on: bool,
    pub switches: Channels,
    pub visible: Channels,
    pub foreground: bool,
}

impl HudStatus {
    pub fn label(self, channel: Channel, resources: ChannelStatus) -> &'static str {
        if !self.switches.enabled(channel) {
            "已关闭"
        } else if !self.master_on {
            "开启 · 总开关已关"
        } else if self.visible.enabled(channel) {
            "开启 · 显示中"
        } else if resources != ChannelStatus::Ready {
            "开启 · 资源未就绪"
        } else if !self.foreground {
            "开启 · 游戏在后台"
        } else {
            "开启 · 等待字幕"
        }
    }
}

/// Live telemetry scraped from the capture/match threads. Kept in atomics so
/// the status file can report it without threading a handle everywhere; the
/// sentinels mean "not measured yet" rather than a real zero.
pub static LEVEL_DB_CENTI: AtomicI32 = AtomicI32::new(i32::MIN);
/// Per-channel packet drops. A drop means the matcher fell behind the capture
/// thread and lost audio outright, so it has to say *which* channel lost it:
/// one global counter made every channel look equally broken.
pub static PACKETS_DROPPED: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
pub static MATCH_MICROS: AtomicU64 = AtomicU64::new(0);

/// Record the input level (dBFS) of the most recent audio packet.
pub fn note_level(db: f32) {
    if db.is_finite() {
        LEVEL_DB_CENTI.store((db * 100.0) as i32, Ordering::Relaxed);
    }
}

/// Count one packet the matcher queue could not accept, returning that
/// channel's running total.
pub fn note_drop(channel: Channel) -> u64 {
    let index = match channel {
        Channel::Radio => 0,
        Channel::Music => 1,
        Channel::Npc => 2,
        Channel::Police => 3,
    };
    PACKETS_DROPPED[index].fetch_add(1, Ordering::Relaxed) + 1
}

/// Every channel's drop total.
pub fn drops_total() -> u64 {
    PACKETS_DROPPED
        .iter()
        .map(|counter| counter.load(Ordering::Relaxed))
        .sum()
}

/// One channel's drop total.
pub fn drops_for(channel: Channel) -> u64 {
    let index = match channel {
        Channel::Radio => 0,
        Channel::Music => 1,
        Channel::Npc => 2,
        Channel::Police => 3,
    };
    PACKETS_DROPPED[index].load(Ordering::Relaxed)
}

/// Record how long the last window took to match.
pub fn note_match(elapsed: std::time::Duration) {
    MATCH_MICROS.store(elapsed.as_micros() as u64, Ordering::Relaxed);
}

#[derive(Serialize)]
struct Telemetry {
    level_db: Option<f32>,
    drops: u64,
    drops_by_channel: [u64; 4],
    match_ms: u64,
}

impl Telemetry {
    fn snapshot() -> Self {
        let centi = LEVEL_DB_CENTI.load(Ordering::Relaxed);
        let mut drops_by_channel = [0u64; 4];
        for (slot, counter) in drops_by_channel.iter_mut().zip(PACKETS_DROPPED.iter()) {
            *slot = counter.load(Ordering::Relaxed);
        }
        Self {
            level_db: (centi != i32::MIN).then(|| centi as f32 / 100.0),
            drops: drops_by_channel.iter().sum(),
            drops_by_channel,
            match_ms: MATCH_MICROS.load(Ordering::Relaxed) / 1000,
        }
    }
}

#[derive(Serialize)]
struct Written<'a> {
    #[serde(flatten)]
    report: &'a Report,
    telemetry: Telemetry,
}

#[derive(Serialize, Deserialize)]
pub struct Report {
    pid: u32,
    process_start: u64,
    root: PathBuf,
    language: String,
    pub channels: [ChannelStatus; 4],
    /// Why a channel failed to load. Empty unless that channel is `Failed`.
    #[serde(default)]
    pub details: [String; 4],
    /// Database version the running game actually opened.
    #[serde(default)]
    pub loaded: [String; 4],
    #[serde(default)]
    pub hud: Option<HudStatus>,
    /// 游戏内探针（ViceHook）的实际验证结果：模块有没有加载、导出齐不齐。
    #[serde(default)]
    pub game_data: Option<crate::game_data_state::GameDataState>,
    #[serde(default)]
    pub viewport: Option<[i32; 2]>,
}

impl Report {
    pub fn new(pid: u32, root: PathBuf, language: String) -> Option<Self> {
        Some(Self {
            pid,
            process_start: process_start(pid)?,
            root,
            language,
            channels: [ChannelStatus::Loading; 4],
            details: Default::default(),
            loaded: Default::default(),
            hud: None,
            game_data: None,
            viewport: None,
        })
    }

    pub fn write(&self, directory: &Path) -> Result<()> {
        let temporary = directory.join(format!("hearclear-status.{}.tmp", self.pid));
        let result = (|| {
            let written = Written {
                report: self,
                telemetry: Telemetry::snapshot(),
            };
            fs::write(&temporary, serde_json::to_vec(&written)?)?;
            fs::rename(&temporary, directory.join(STATUS_FILE))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    pub fn matches_resources(&self, root: &Path, language: &str) -> bool {
        self.root == root && self.language == language
    }

    /// 游戏实际正在使用的资源目录。
    pub fn resource_root(&self) -> &Path {
        &self.root
    }

    pub fn running(directory: &Path) -> Option<Self> {
        let read: Self = crate::library::read_json(&directory.join(STATUS_FILE)).ok()?;
        (process_start(read.pid) == Some(read.process_start)).then_some(read)
    }
}


fn process_start(pid: u32) -> Option<u64> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process == 0 {
        return None;
    }
    let empty = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (empty, empty, empty, empty);
    let ok = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    let mut exit_code = 0;
    let active = unsafe { GetExitCodeProcess(process, &mut exit_code) } != 0
        && exit_code == STILL_ACTIVE as u32;
    unsafe { CloseHandle(process) };
    if ok == 0 || !active {
        return None;
    }
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}
