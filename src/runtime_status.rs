//! Share the running DLL's channel states with the separate settings process.

use crate::{
    radio::{resource_present, Channel},
    Channels, Result,
};
use serde::{Deserialize, Serialize};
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

const STATUS_FILE: &str = "hearclear-status.json";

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
            viewport: None,
        })
    }

    pub fn write(&self, directory: &Path) -> Result<()> {
        let temporary = directory.join(format!("hearclear-status.{}.tmp", self.pid));
        let result = (|| {
            fs::write(&temporary, serde_json::to_vec(self)?)?;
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
