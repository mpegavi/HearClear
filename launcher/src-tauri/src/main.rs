#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! HearClear 设置界面（Tauri 原型）的后端。
//!
//! 只做两件事：把 `hearclear.json` 读出来交给前端（`bootstrap`），以及把前端
//! 改完的整份配置校验后写回去（`save_settings`）。校验与落盘都复用 `hearclear`
//! 库里的 `Settings::read` / `Settings::save`，界面本身不碰文件。

mod app_update;
mod dialogs;
mod install;
mod net;
mod preview;
mod vicehook;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use hearclear::{
    database_version::{installed_details, BUNDLED_VERSION},
    hud_layout::{HudPanel, Module},
    radio::Channel,
    release_catalog::{Catalog, Pack, Source},
    subtitle_updates::{self, Status as SubtitleStatus},
    Settings, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY,
};
use tauri::Emitter;
use serde_json::{json, Map, Value};

const SETTINGS_FILE: &str = "hearclear.json";

/// 旧设置程序里优先排在前面的字体顺序（影响字体下拉的常用度）。
const PREFERRED_FONTS: &[&str] = &[
    "Microsoft YaHei",
    "Microsoft JhengHei UI",
    "Microsoft JhengHei",
    "微软雅黑",
    "微軟正黑體",
    "SimHei",
    "SimSun",
    "NSimSun",
    "DengXian",
    "黑体",
    "宋体",
    "等线",
    "KaiTi",
    "FangSong",
    "楷体",
    "仿宋",
    "Noto Sans CJK SC",
    "Noto Serif CJK SC",
    "Source Han Sans SC",
    "Source Han Serif SC",
    "Segoe UI",
    "Tahoma",
    "Arial",
];

/// 随包分发的字体家族与文件名前缀（`HearClear-fonts/` 目录里）。
const BUNDLED_FONTS: [(&str, &str); 2] = [
    ("Source Han Sans SC", "SourceHanSans"),
    ("Roboto Condensed", "RobotoCondensed"),
];

/// 系统字体枚举失败时的兜底列表。
const FALLBACK_FONTS: &[&str] = &[
    DEFAULT_FONT_FAMILY,
    "Source Han Sans SC",
    "Roboto Condensed",
    "PingFang SC",
    "Hiragino Sans GB",
    "Microsoft YaHei",
    "SimHei",
    "Noto Sans CJK SC",
    "Segoe UI",
    "Arial",
];

/// 配置所在目录。
///
/// 正式运行时与 `HearClear-setup` 一致：可执行文件旁边（和 `HearClear.dll` 同目录）。
/// 开发模式（`npm run tauri dev` / debug 构建）下落在 `launcher/.dev-data/`，方便
/// 本机看效果，不会误改游戏目录里的真实配置。可以用 `HEARCLEAR_DIR` 覆盖。
fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("HEARCLEAR_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if cfg!(debug_assertions) {
        // src-tauri 的上一级就是 launcher/，路径不带 `..`，显示出来干净。
        if let Some(launcher) = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent() {
            return launcher.join(".dev-data");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|path| path.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn settings_path(directory: &Path) -> PathBuf {
    directory.join(SETTINGS_FILE)
}

/// 把已经开着的设置窗口调到前台：优先按锁文件里的 PID 找它的窗口，
/// 找不到（例如旧版本还没写 PID）再按标题找。
#[cfg(windows)]
fn activate_existing_window(pid: Option<u32>) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, FindWindowW, GetWindowTextLengthW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow,
        SW_RESTORE, SW_SHOW,
    };
    struct Search {
        pid: u32,
        found: HWND,
    }
    unsafe extern "system" fn find_window(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Search);
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if owner == search.pid
            && unsafe { IsWindowVisible(hwnd) } != 0
            && unsafe { GetWindowTextLengthW(hwnd) } > 0
        {
            search.found = hwnd;
            return 0;
        }
        1
    }
    for attempt in 0..15 {
        let mut hwnd = 0;
        if let Some(pid) = pid.filter(|pid| *pid != 0) {
            let mut search = Search { pid, found: 0 };
            unsafe {
                EnumWindows(
                    Some(find_window),
                    &mut search as *mut Search as LPARAM,
                );
            }
            hwnd = search.found;
        }
        if hwnd == 0 {
            for title in ["HearClear 设置", "HearClear Settings", "HearClear"] {
                let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                hwnd = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
                if hwnd != 0 {
                    break;
                }
            }
        }
        if hwnd != 0 {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
            }
            return;
        }
        // 第一次启动可能还在建窗口；稍等一下再找一次。
        if attempt < 14 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(not(windows))]
fn activate_existing_window(_pid: Option<u32>) {}

/// 单实例锁：同一个用户会话里只允许开一个设置窗口。
///
/// 锁文件放在临时目录；进程正常退出或崩溃时由系统自动释放。第二次启动拿不到锁时
/// 把已有窗口调到前台并退出，不再开第二个窗口。返回值必须一直持有到程序结束。
fn acquire_single_instance() -> Option<std::fs::File> {
    use fs2::FileExt;
    use std::io::Write;
    let path = std::env::temp_dir().join("HearClear-Setup.lock");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)
        .ok()?;
    match file.try_lock_exclusive() {
        Ok(()) => {
            // 记下当前进程 PID，第二次启动按 PID 找到这个进程的窗口调到前台。
            let _ = file.set_len(0);
            let _ = write!(file, "{}", std::process::id());
            Some(file)
        }
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || matches!(error.raw_os_error(), Some(32 | 33)) =>
        {
            let pid = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            activate_existing_window(pid);
            None
        }
        // 锁文件本身出问题时不阻止程序启动（宁可多开也不能打不开设置）。
        Err(_) => Some(file),
    }
}

/// 模块在 JSON 里的键名（与 `BlockStyles` 的 camelCase 一致）。
fn module_key(module: Module) -> &'static str {
    match module {
        Module::Dialogue => "dialogue",
        Module::Lyrics => "lyrics",
        Module::Npc => "npc",
        Module::PoliceRadio => "policeRadio",
        Module::PoliceStatus => "policeStatus",
    }
}

/// 把 `Settings` 转成前端用的 JSON。
///
/// `channel_hotkeys` 为 `None` 时展开成内置默认值（与 `Settings::channel_hotkeys()`
/// 一致），否则界面上「频道状态」的快捷键会是空的。
fn settings_json(settings: &Settings) -> Result<Value, String> {
    let mut value = serde_json::to_value(settings).map_err(|error| error.to_string())?;
    if value.get("channel_hotkeys").is_none_or(Value::is_null) {
        let keys: Vec<Value> = settings
            .channel_hotkeys()
            .into_iter()
            .map(|key| key.map_or(Value::Null, |key| json!(key.to_string())))
            .collect();
        value["channel_hotkeys"] = Value::Array(keys);
    }
    Ok(value)
}

/// 每个模块的默认色（`Module::default_inks_for`）：原版外观与动态状态卡外观。
///
/// 颜色留空时界面的色块按它显示。`default_inks_for` 给的是渲染端用的 BGR 顺序，
/// 这里转成界面显示用的 `#RRGGBB`。
fn inks_json(upstream: bool) -> Value {
    let mut map = Map::new();
    for module in Module::ALL {
        let [prefix, body] = module.default_inks_for(upstream);
        let hex = |[b, g, r]: [u8; 3]| format!("#{r:02X}{g:02X}{b:02X}");
        map.insert(
            module_key(module).to_owned(),
            json!({ "prefix": hex(prefix), "body": hex(body) }),
        );
    }
    Value::Object(map)
}

/// 每个模块在 1920×1080 与给定设置下的字号（`HudPanel::place` 算出来的结果）。
///
/// 界面上字号输入框的「留空将是多少」提示用这份数据，而不是在前端写死数字。
fn panel_defaults_for(settings: &Settings) -> Value {
    let mut map = Map::new();
    for module in Module::ALL {
        let panel = HudPanel::place(module, [1920, 1080], settings, None);
        map.insert(
            module_key(module).to_owned(),
            json!({
                "fontSize": panel.font_size,
                "prefixSize": panel.prefix_size,
                "secondarySize": panel.secondary_size,
                "headingSize": panel.heading_size,
            }),
        );
    }
    Value::Object(map)
}

/// 原版（静态常驻文字卡）与动态状态卡外观各一套默认字号：两套的警情卡 / 警频
/// 默认字号不同（20/18、15/18 等），界面按当前外观选对应的那一套作占位提示。
fn panel_defaults_json() -> Value {
    let persistent = Settings::default();
    let mut upstream = Settings::default();
    upstream.subtitle_styles.police_card_style = hearclear::PoliceCardStyle::Upstream;
    json!({
        "persistent": panel_defaults_for(&persistent),
        "upstream": panel_defaults_for(&upstream),
    })
}

/// 随包字体目录：数据目录及其上级目录下的 `HearClear-fonts/`。
///
/// 正式安装时字体和 exe 放在同一目录；开发模式（`launcher/.dev-data`）下
/// 向上找两级即可命中 `project/HearClear-fonts/`。
fn bundled_font_dirs(directory: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut current = Some(directory);
    for _ in 0..3 {
        if let Some(dir) = current {
            dirs.push(dir.join("HearClear-fonts"));
            current = dir.parent();
        }
    }
    dirs
}

fn has_bundled_font(directory: &Path, prefix: &str) -> bool {
    bundled_font_dirs(directory).iter().any(|dir| {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            })
            .unwrap_or(false)
    })
}

/// 字体候选列表：系统字体（`font-kit` 枚举）加随包字体。
///
/// 顺序与旧设置程序 `installed_fonts` 一致：自动、默认字体、随包字体、
/// 常用字体，其余按名称字典序。
fn font_options(directory: &Path) -> Vec<String> {
    let mut system: BTreeMap<String, String> = BTreeMap::new();
    match font_kit::source::SystemSource::new().all_families() {
        Ok(families) => {
            for name in families {
                let name = name.trim().to_owned();
                if !name.is_empty() && !name.starts_with('@') {
                    system.entry(name.to_lowercase()).or_insert(name);
                }
            }
        }
        Err(_) => {
            for name in FALLBACK_FONTS {
                system.insert((*name).to_lowercase(), (*name).to_owned());
            }
        }
    }
    let mut choices = vec![AUTO_FONT_FAMILY.to_owned(), DEFAULT_FONT_FAMILY.to_owned()];
    for (family, prefix) in BUNDLED_FONTS {
        if has_bundled_font(directory, prefix) && !choices.iter().any(|c| c == family) {
            choices.push(family.to_owned());
            system.remove(&family.to_lowercase());
        }
    }
    system.remove(&DEFAULT_FONT_FAMILY.to_lowercase());
    for name in PREFERRED_FONTS {
        if let Some(found) = system.remove(&name.to_lowercase()) {
            choices.push(found);
        }
    }
    choices.extend(system.into_values());
    choices
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    /// 当前配置（`hearclear.json` 读出来，或者没有文件时的默认设置）。
    settings: Value,
    /// 各项默认值，界面上的「恢复默认」按它写回。
    defaults: Value,
    version: String,
    /// 内置语音库版本（`database_version::BUNDLED_VERSION`）。
    bundled_version: String,
    directory: String,
    platform: String,
    fonts: Vec<String>,
    /// 五个模块的默认色：`{ persistent: {...}, upstream: {...} }`。
    inks: Value,
    /// 五个模块在默认设置下的字号（字号输入框的占位提示）。
    panel_defaults: Value,
    /// 当前设置下歌词实际生效的显示模式（`scroll` / `single-line`）：配置里
    /// `lyrics_mode` 留空时，界面按它显示下拉框的当前选中项。
    lyrics_mode: String,
    load_error: Option<String>,
}

/// 查上游资源更新：识别库目录 + 语言包索引 + 已装状态。
fn check_updates_impl(settings: Value) -> Result<Value, String> {
    let parsed = parse_settings(settings)?;
    let directory = data_dir();
    let root = parsed.resource_root(&directory);
    let mut fetcher = net::Curl;

    let catalog = Catalog::check(&mut fetcher, Some(&directory));
    let details: [Option<hearclear::database_version::InstalledDetails>; 4] =
        std::array::from_fn(|index| {
            installed_details(&root, Channel::ALL[index])
                .ok()
                .flatten()
        });
    let mut packages = Map::new();
    for pack in Pack::ALL {
        let key = channel_key(pack.channel());
        if let Some(item) = catalog.get(pack) {
            let source = match &item.source {
                Source::Independent => json!({ "kind": "independent" }),
                Source::Bundle { tag, .. } => json!({ "kind": "bundle", "tag": tag }),
            };
            // 和安装时用同一个判断（版本号 + 修订号）：完整包只升了程序版本、
            // 识别库内容没变时，界面不该一直挂着「可更新」。
            let current = details[pack.channel() as usize].as_ref().is_some_and(|found| {
                hearclear::release_catalog::is_current(
                    item,
                    Some(found.version),
                    found.revision.as_deref(),
                )
            });
            packages.insert(
                key.to_owned(),
                json!({
                    "version": item.version.to_string(),
                    "filename": item.filename,
                    "size": item.size,
                    "slim_size": item.slim_size,
                    "published": item.published,
                    "revision": item.revision,
                    "source": source,
                    "upToDate": current,
                }),
            );
        }
    }

    let mut installed = Map::new();
    for channel in Channel::ALL {
        let entry = match installed_details(&root, channel) {
            Ok(Some(found)) => json!({
                "installed": true,
                "version": found.version.to_string(),
                "revision": found.revision,
                "mode": found.mode.unwrap_or_else(|| "full".into()),
            }),
            Ok(None) => json!({ "installed": false }),
            Err(error) => json!({ "installed": false, "error": error.to_string() }),
        };
        installed.insert(channel_key(channel).to_owned(), entry);
    }

    let subtitles = subtitle_check(&mut fetcher, &root, &parsed.language);
    Ok(json!({
        "root": root.to_string_lossy(),
        "language": parsed.language,
        "catalog": {
            "newest": catalog.newest.to_string(),
            "offline": catalog.offline,
            "cached": catalog.cached,
            "status": catalog.status,
            "packages": packages,
            "upgrade": catalog.upgrade.as_ref().map(|upgrade| json!({
                "filename": upgrade.filename,
                "size": upgrade.size,
                "published": upgrade.published,
                "url": upgrade.url,
            })),
            "bundle": catalog.bundle.as_ref().map(|bundle| json!({
                "tag": bundle.tag,
                "published": bundle.published,
            })),
        },
        "installed": Value::Object(installed),
        "subtitles": subtitles,
    }))
}

/// 字幕语言包索引与当前语言的检查结果。
fn subtitle_check(fetcher: &mut net::Curl, root: &Path, locale: &str) -> Value {
    let index = match subtitle_updates::fetch_index(fetcher) {
        Ok(index) => index,
        Err(error) => return json!({ "error": error.to_string() }),
    };
    let label = index
        .locales
        .get(locale)
        .cloned()
        .unwrap_or_else(|| locale.to_owned());
    let surveys = subtitle_updates::survey(root, locale, &index);
    let mut items = Vec::new();
    for resource in ["radio", "music", "npc", "police_unified"] {
        let row = index
            .approved(locale)
            .find(|row| row.resource_id == resource);
        let survey = surveys.iter().find(|item| item.resource_id == resource);
        let (Some(row), Some(survey)) = (row, survey) else {
            items.push(json!({ "resource": resource, "state": "missing" }));
            continue;
        };
        let entry = match &survey.status {
            SubtitleStatus::Current { revision } => {
                json!({ "resource": resource, "state": "current", "revision": revision })
            }
            SubtitleStatus::Available { bytes } => {
                let plan = subtitle_updates::plan_update(row, root).ok();
                let from = plan.as_ref().and_then(|plan| plan.from_revision);
                let to = plan
                    .as_ref()
                    .map(|plan| plan.to_revision)
                    .unwrap_or(row.resource_revision);
                let size = plan.as_ref().map(|plan| plan.bytes()).unwrap_or(*bytes);
                json!({
                    "resource": resource,
                    "state": if from.is_some() { "update" } else { "install" },
                    "fromRevision": from,
                    "toRevision": to,
                    "bytes": size,
                })
            }
            SubtitleStatus::MissingAudio => json!({
                "resource": resource, "state": "needs-library", "detail": "缺少或读不到已安装的识别库",
            }),
            SubtitleStatus::IncompatibleAudio { installed, expected } => json!({
                "resource": resource,
                "state": "needs-library",
                "detail": format!("已装识别库的音频修订 {installed} 与语言包要求 {expected} 不一致"),
            }),
            SubtitleStatus::DifferentTier { tier } => {
                json!({ "resource": resource, "state": "tier", "tier": tier })
            }
            SubtitleStatus::UnsupportedResource => {
                json!({ "resource": resource, "state": "unsupported" })
            }
            SubtitleStatus::Unavailable => json!({ "resource": resource, "state": "unavailable" }),
        };
        items.push(entry);
    }
    json!({
        "locale": locale,
        "label": label,
        "published": index.published,
        "items": items,
    })
}

#[tauri::command]
async fn check_updates(settings: Value) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || check_updates_impl(settings))
        .await
        .map_err(|error| error.to_string())?
}

fn load_bootstrap(directory: &Path) -> Result<Bootstrap, String> {
    let path = settings_path(directory);
    let (settings, load_error) = match Settings::read(&path) {
        Ok(settings) => (settings, None),
        Err(error) => (Settings::default(), Some(format!("读取配置失败：{error}"))),
    };
    let defaults = Settings::default();
    let layout = settings
        .use_custom_layout
        .then(|| settings.load_hud_layout(directory).ok().flatten())
        .flatten();
    let lyrics_mode = match settings.subtitle_styles.lyrics_mode(layout.as_ref()) {
        hearclear::LyricsMode::Scroll => "scroll",
        hearclear::LyricsMode::SingleLine => "single-line",
    };
    Ok(Bootstrap {
        settings: settings_json(&settings)?,
        defaults: settings_json(&defaults)?,
        version: env!("HEARCLEAR_VERSION").to_owned(),
        bundled_version: BUNDLED_VERSION.to_string(),
        directory: directory.to_string_lossy().to_string(),
        platform: std::env::consts::OS.to_owned(),
        fonts: font_options(directory),
        inks: json!({ "persistent": inks_json(false), "upstream": inks_json(true) }),
        panel_defaults: panel_defaults_json(),
        lyrics_mode: lyrics_mode.to_owned(),
        load_error,
    })
}

fn write_settings(directory: &Path, settings: Value) -> Result<Value, String> {
    let parsed: Settings =
        serde_json::from_value(settings).map_err(|error| format!("配置格式有误：{error}"))?;
    let path = settings_path(directory);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("无法创建目录：{error}"))?;
    }
    parsed.save(&path).map_err(|error| error.to_string())?;
    settings_json(&parsed)
}

/// 频道的键名（与 `Settings.channels` 一致）。
fn channel_key(channel: Channel) -> &'static str {
    match channel {
        Channel::Radio => "radio",
        Channel::Music => "music",
        Channel::Npc => "npc",
        Channel::Police => "police",
    }
}

/// 频道页「资源 / 游戏内状态」：游戏在跑时读它上报的 `hearclear-status.json`，
/// 不在跑（或不是这里设的资源目录）就按磁盘上的安装情况给出资源状态。
/// 逻辑与旧设置程序的 `refresh_channels` 一致。
fn channel_live_json(directory: &Path, settings: &Settings) -> Value {
    let root = settings.resource_root(directory);
    let default_note = "勾选设置默认开关。「游戏内状态」会跟随游戏内的快捷键刷新。";
    let mut channels = Map::new();
    #[cfg(windows)]
    let (running, note) = {
        use hearclear::database_version::installed_version;
        use hearclear::runtime_status::{ChannelStatus, Report};
        let names = ["电台与播客", "音乐歌词", "NPC 对白", "警频播报"];
        let live = Report::running(directory);
        let resources = live
            .as_ref()
            .filter(|report| report.matches_resources(&root, &settings.language));
        for (index, channel) in Channel::ALL.into_iter().enumerate() {
            let status = resources.map_or_else(
                || ChannelStatus::inspect(&root, channel),
                |report| report.channels[index],
            );
            let live_label = live.as_ref().map_or("游戏未运行", |report| {
                report.hud.map_or("状态未上报", |hud| hud.label(channel, status))
            });
            channels.insert(
                channel_key(channel).to_owned(),
                json!({
                    "resource": status.label(),
                    "live": live_label,
                    "detail": live
                        .as_ref()
                        .map(|report| report.details[index].clone())
                        .unwrap_or_default(),
                }),
            );
        }
        let note = resources
            .and_then(|report| {
                report
                    .details
                    .iter()
                    .enumerate()
                    .find(|(index, detail)| {
                        report.channels[*index] == ChannelStatus::Failed && !detail.is_empty()
                    })
                    .map(|(index, detail)| format!("{}：{detail}", names[index]))
                    .or_else(|| {
                        report.loaded.iter().enumerate().find_map(|(index, loaded)| {
                            let loaded = loaded
                                .parse::<hearclear::database_version::DatabaseVersion>()
                                .ok()?;
                            let installed = installed_version(&root, Channel::ALL[index])
                                .ok()
                                .flatten()?;
                            (installed > loaded).then(|| {
                                format!("{}有新版本。在游戏里关掉再打开该频道后加载。", names[index])
                            })
                        })
                    })
                    .or_else(|| {
                        report.channels.iter().enumerate().find_map(|(index, status)| {
                            (*status == ChannelStatus::Missing
                                && installed_version(&root, Channel::ALL[index])
                                    .ok()
                                    .flatten()
                                    .is_some())
                            .then(|| {
                                format!("{}已安装。在游戏里关掉再打开该频道后加载。", names[index])
                            })
                        })
                    })
            })
            .or_else(|| {
                live.as_ref()
                    .filter(|report| !report.matches_resources(&root, &settings.language))
                    .map(|report| {
                        format!(
                            "游戏正在用另一个资源目录：{}。这里设置的是：{}",
                            report.resource_root().display(),
                            root.display()
                        )
                    })
            })
            .unwrap_or_else(|| default_note.to_owned());
        (live.is_some(), note)
    };
    #[cfg(not(windows))]
    let (running, note) = {
        for channel in Channel::ALL {
            let resource = match installed_details(&root, channel) {
                Ok(Some(_)) => "已安装 · 待加载",
                Ok(None) => "未安装",
                Err(_) => "加载失败",
            };
            channels.insert(
                channel_key(channel).to_owned(),
                json!({ "resource": resource, "live": "游戏未运行", "detail": "" }),
            );
        }
        (false, default_note.to_owned())
    };
    json!({
        "running": running,
        "note": note,
        "channels": channels,
        "game_data": runtime_game_data(directory),
    })
}

#[tauri::command]
fn channel_live(settings: Value) -> Result<Value, String> {
    let parsed = parse_settings(settings)?;
    Ok(channel_live_json(&data_dir(), &parsed))
}

/// 解析前端传来的配置 JSON。
fn parse_settings(settings: Value) -> Result<Settings, String> {
    serde_json::from_value(settings).map_err(|error| format!("配置格式有误：{error}"))
}

/// 资源目录里四个频道的识别库安装状态（复用 `database_version::installed_details`）。
fn resource_status_json(directory: &Path, settings: &Settings) -> Value {
    let root = settings.resource_root(directory);
    let mut channels = Map::new();
    for channel in Channel::ALL {
        let entry = match installed_details(&root, channel) {
            Ok(Some(details)) => json!({
                "installed": true,
                "version": details.version.to_string(),
                "revision": details.revision,
                "mode": details.mode.unwrap_or_else(|| "full".into()),
            }),
            Ok(None) => json!({ "installed": false }),
            Err(error) => json!({ "installed": false, "error": error.to_string() }),
        };
        channels.insert(channel_key(channel).to_owned(), entry);
    }
    json!({ "root": root.to_string_lossy(), "channels": channels })
}

#[tauri::command]
fn resource_status(settings: Value) -> Result<Value, String> {
    let parsed = parse_settings(settings)?;
    Ok(resource_status_json(&data_dir(), &parsed))
}

/// 位置预览的几何：每个模块在 1920×1080 视口下的矩形（比例 0..1），
/// 以及旧设置程序读数需要的像素值与布局文件锚点。
///
/// 复用 `HudPanel::place`（与游戏内、旧设置程序同一套摆放规则），把
/// `position` / `size` 覆盖、布局文件与默认尺寸全部算进去。
fn preview_layout_json(directory: &Path, settings: &Settings) -> Value {
    let layout = settings
        .use_custom_layout
        .then(|| settings.load_hud_layout(directory).ok().flatten())
        .flatten();
    let mut modules = Map::new();
    for module in Module::ALL {
        let panel = HudPanel::place(module, [1920, 1080], settings, layout.as_ref());
        let [px_x, px_y, px_w, px_h] = panel.bounds;
        // 旧读数：顶部对齐的模块（歌词等）报顶边，其余报底边。
        let readout_y = if panel.top_inset.is_some() {
            px_y
        } else {
            px_y + px_h
        };
        let file = layout.as_ref().map(|layout| {
            let (file_x, file_y, file_scale, file_wrap) = layout.anchor(module);
            json!({
                "x": file_x,
                "y": file_y,
                "scale": file_scale,
                "wrap": file_wrap,
            })
        });
        let block = settings.subtitle_styles.blocks.get(module);
        let (scale_pct, wrap_pct) = match &file {
            Some(file) => {
                let file_scale = file["scale"].as_f64().unwrap_or(1.0);
                let file_wrap = file["wrap"].as_f64().unwrap_or(1.0);
                let scale = block.scale.unwrap_or(file_scale);
                let wrap = block.wrap_width.unwrap_or(file_wrap);
                let wrap_pct = matches!(module, Module::Dialogue | Module::Npc).then_some(wrap * 100.0);
                (Some(scale * 100.0), wrap_pct)
            }
            None => (None, None),
        };
        modules.insert(
            module_key(module).to_owned(),
            json!({
                "x": f64::from(px_x) / 1920.0,
                "y": f64::from(px_y) / 1080.0,
                "width": f64::from(px_w) / 1920.0,
                "height": f64::from(px_h) / 1080.0,
                "pxX": px_x,
                "pxY": px_y,
                "pxWidth": px_w,
                "pxHeight": px_h,
                "readoutY": readout_y,
                "topAligned": panel.top_inset.is_some(),
                // 样例字幕的样式：字号（1920×1080 设计像素）、字距与颜色/不透明度。
                "fontSize": panel.font_size,
                "prefixSize": panel.prefix_size,
                "secondarySize": panel.secondary_size,
                "headingSize": panel.heading_size,
                "letterSpacing": panel.letter_spacing,
                "paint": panel.paint,
                "file": file,
                "scalePct": scale_pct,
                "wrapPct": wrap_pct,
            }),
        );
    }
    let lyrics_position = settings.subtitle_styles.lyrics_position;
    let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout.as_ref());
    json!({
        "viewport": [1920, 1080],
        "hasLayout": layout.is_some(),
        "lyrics": {
            "position": lyrics_position,
            "mode": lyrics_mode,
        },
        "modules": modules,
    })
}

#[tauri::command]
fn preview_layout(settings: Value) -> Result<Value, String> {
    let parsed = parse_settings(settings)?;
    Ok(preview_layout_json(&data_dir(), &parsed))
}

#[tauri::command]
fn bootstrap() -> Result<Bootstrap, String> {
    load_bootstrap(&data_dir())
}

#[tauri::command]
fn save_settings(settings: Value) -> Result<Value, String> {
    write_settings(&data_dir(), settings)
}

/// 安装任务的取消标志。
#[derive(Default)]
struct CancelFlag(Mutex<Option<Arc<AtomicBool>>>);

#[tauri::command]
async fn install_selected(
    app: tauri::AppHandle,
    state: tauri::State<'_, CancelFlag>,
    settings: Value,
    items: Vec<Value>,
    free_old: Option<bool>,
    mode: Option<String>,
) -> Result<Value, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut slot = state
            .0
            .lock()
            .map_err(|_| "安装状态不可用。".to_owned())?;
        *slot = Some(cancel.clone());
    }
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let status_handle = handle.clone();
        let progress_handle = handle.clone();
        install::install_selected(
            settings,
            &items,
            free_old.unwrap_or(false),
            mode.as_deref(),
            &move |label: &str, text: &str| {
                let _ = status_handle.emit("install-status", json!({ "label": label, "text": text }));
            },
            &move |label: &str, done: u64, total: u64| {
                let _ = progress_handle
                    .emit("install-progress", json!({ "label": label, "done": done, "total": total }));
            },
            &cancel,
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    {
        let mut slot = state
            .0
            .lock()
            .map_err(|_| "安装状态不可用。".to_owned())?;
        *slot = None;
    }
    result
}

#[tauri::command]
fn cancel_install(state: tauri::State<'_, CancelFlag>) -> Result<(), String> {
    let slot = state
        .0
        .lock()
        .map_err(|_| "安装状态不可用。".to_owned())?;
    if let Some(cancel) = slot.as_ref() {
        cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// 程序自身更新：读公开更新源，有新版本就下载、校验、展开并写好替换脚本。
///
/// 状态与下载进度通过 `app-update-status` / `app-update-progress` 事件回传。
/// 返回 `{ version }`：空串表示已是最新版本，否则是准备好的新版本号。
#[tauri::command]
async fn check_app_update(app: tauri::AppHandle) -> Result<Value, String> {
    let exe_dir = current_exe_dir()?;
    let status_handle = app.clone();
    let progress_handle = app.clone();
    let version = tauri::async_runtime::spawn_blocking(move || {
        let cancel = AtomicBool::new(false);
        app_update::check_and_prepare(
            &exe_dir,
            &cancel,
            &move |text: String| {
                let _ = status_handle.emit("app-update-status", json!({ "text": text }));
            },
            &move |done: u64, total: u64| {
                let _ = progress_handle
                    .emit("app-update-progress", json!({ "done": done, "total": total }));
            },
        )
    })
    .await
    .map_err(|error| error.to_string())??;
    Ok(json!({ "version": version, "current": app_update::CURRENT }))
}

/// 启动替换脚本并退出当前进程：脚本等本进程退出后覆盖文件并重新启动程序（仅 Windows）。
#[tauri::command]
fn launch_app_update(app: tauri::AppHandle) -> Result<(), String> {
    let exe_dir = current_exe_dir()?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let script = exe_dir.join("apply-hearclear-update.cmd");
        if !script.is_file() {
            return Err("没有找到更新脚本，请重新下载更新。".to_owned());
        }
        // 替换脚本没有控制台窗口：它等本进程退出后再覆盖文件并重启程序。
        let mut command = std::process::Command::new("cmd");
        command
            .current_dir(&exe_dir)
            .args(["/C", "apply-hearclear-update.cmd"])
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
            .spawn()
            .map_err(|error| format!("无法启动更新脚本：{error}"))?;
        app.exit(0);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, exe_dir);
        Err("程序自动替换只在 Windows 上可用，请从项目发布页手动下载新版本。".to_owned())
    }
}

fn current_exe_dir() -> Result<PathBuf, String> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_path_buf()))
        .ok_or_else(|| "找不到程序所在目录。".to_owned())
}

/// 可选组件 ViceHook 的本地状态（是否已安装、版本、位置）。
#[tauri::command]
fn vicehook_status() -> Result<Value, String> {
    let directory = data_dir();
    let status = vicehook::status(&directory);
    let mut value = serde_json::to_value(status).map_err(|error| error.to_string())?;
    value["runtime"] = runtime_game_data(&directory);
    Ok(value)
}

/// 游戏里上一次跑出来的探针结果：模块有没有被加载、导出齐不齐。
///
/// 设置程序只看得到文件在不在目录里；真正决定游戏数据能不能用的是游戏进程
/// 里有没有加载它。这份结果由游戏里的 DLL 写进 `hearclear-status.json`。
fn runtime_game_data(directory: &Path) -> Value {
    use hearclear::game_data_state;
    // 游戏在跑的时候它写这一局的结果，关掉游戏以后文件里留的还是上一次，
    // 两种情况都能在界面上看到「上次有没有真的加载上」。
    let path = directory.join(game_data_state::STATUS_FILE);
    match game_data_state::last_game_data(&path) {
        Some(state) => json!({
            "state": state.state,
            "label": state.state.label(),
            "detail": state.detail,
            "at": state.at,
            // 结构化信息：组件版本、游戏构建、锚点健康度、提示。界面直接读这些
            // 字段显示，不用从 detail 那句人话里抠。
            "parts": state.parts,
        }),
        None => Value::Null,
    }
}

/// 下载、校验并安装/更新 ViceHook；状态与下载进度通过事件回传。
///
/// 只在 Windows 上可用：安装器会用官方脚本把 `ViceHook.dll` 放进与 `HearClear.dll`
/// 相同的 mods 目录（以及本机其它已识别的加载器目录），只装核心组件，不装菜单。
#[tauri::command]
async fn install_vicehook(app: tauri::AppHandle) -> Result<Value, String> {
    let directory = data_dir();
    let status_handle = app.clone();
    let progress_handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let cancel = AtomicBool::new(false);
        vicehook::install(
            &directory,
            &cancel,
            &move |text: String| {
                let _ = status_handle.emit("vicehook-status", json!({ "text": text }));
            },
            &move |done: u64, total: u64| {
                let _ = progress_handle
                    .emit("vicehook-progress", json!({ "done": done, "total": total }));
            },
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    result.and_then(|status| serde_json::to_value(status).map_err(|error| error.to_string()))
}

/// 原生文件/目录选择窗口：`kind` 为 `file`（界面布局 JSON）或 `directory`（资源目录）。
#[tauri::command]
fn pick_path(app: tauri::AppHandle, kind: String) -> Result<Option<String>, String> {
    let owner = window_owner(&app);
    Ok(dialogs::pick(&kind, owner)?.map(|path| path.to_string_lossy().into_owned()))
}

#[cfg(windows)]
fn window_owner(app: &tauri::AppHandle) -> isize {
    use tauri::Manager;
    app.get_webview_window("main")
        .and_then(|window| window.hwnd().ok())
        .map(|hwnd| hwnd.0 as isize)
        .unwrap_or(0)
}

#[cfg(not(windows))]
fn window_owner(_app: &tauri::AppHandle) -> isize {
    0
}

/// 真实 HUD 预览的一帧：JSON 头（宽、高、各模块可显示行数）+ 随后紧跟 RGBA 像素。
///
/// 只读不写；Windows 上走 `PreviewPainter`，其它平台返回错误（前端会退回几何框）。
#[tauri::command]
async fn preview_frame(
    settings: Value,
    width: i32,
    height: i32,
    selected: Option<String>,
    dragging: bool,
) -> Result<tauri::ipc::Response, String> {
    let parsed = parse_settings(settings)?;
    let directory = data_dir();
    let layout = parsed
        .use_custom_layout
        .then(|| parsed.load_hud_layout(&directory).ok().flatten())
        .flatten();
    let frame = tauri::async_runtime::spawn_blocking(move || {
        preview::render(&directory, parsed, layout, width, height, selected, dragging)
    })
    .await
    .map_err(|error| error.to_string())??;
    let header = serde_json::to_vec(&json!({
        "width": frame.width,
        "height": frame.height,
        "lines": frame.lines,
    }))
    .map_err(|error| error.to_string())?;
    let mut payload = Vec::with_capacity(4 + header.len() + frame.rgba.len());
    payload.extend_from_slice(&(header.len() as u32).to_le_bytes());
    payload.extend_from_slice(&header);
    payload.extend_from_slice(&frame.rgba);
    Ok(tauri::ipc::Response::new(payload))
}

fn main() {
    // 命令行联调入口：`--install <channel>` 装完一个识别库就退出（不进界面）。
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--upgrade-info") {
        let directory = data_dir();
        let settings = Settings::default();
        let root = settings.resource_root(&directory);
        let mut fetcher = net::Curl;
        let catalog = Catalog::check(&mut fetcher, Some(&directory));
        let upgrade = catalog.upgrade.clone().or_else(|| {
            args.iter()
                .position(|arg| arg == "--upgrade-info")
                .and_then(|index| args.get(index + 1).cloned())
                .map(|url| {
                    let filename = url.rsplit('/').next().unwrap_or("upgrade.zip").to_owned();
                    net::Upgrade {
                        filename,
                        digest: String::new(),
                        size: None,
                        url,
                        published: None,
                    }
                })
        });
        match upgrade.as_ref() {
            Some(upgrade) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&install::upgrade_info(upgrade, &root))
                        .unwrap_or_default()
                );
            }
            None => println!("no upgrade asset"),
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--install-radio") {
        // 旧设置程序的本地安装入口：--install-radio <zip> <mods directory>。
        let (Some(archive), Some(directory)) = (args.get(index + 1), args.get(index + 2)) else {
            eprintln!("Usage: hearclear-launcher --install-radio <zip> <mods directory>");
            std::process::exit(2);
        };
        let target = match hearclear::configured_resource_directory(Path::new(directory)) {
            Ok(target) => target,
            Err(error) => {
                eprintln!("HearClear: {error}");
                std::process::exit(1);
            }
        };
        match install::install_local_archive(Path::new(archive), &target) {
            Ok(installed) => println!("{}", installed.summary()),
            Err(error) => {
                eprintln!("HearClear: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--apply-upgrade") {
        let (Some(package), Some(directory)) = (args.get(index + 1), args.get(index + 2)) else {
            eprintln!("Usage: hearclear-launcher --apply-upgrade <subtitle-update dir or zip> <mods directory> [--version x.y.z]");
            std::process::exit(2);
        };
        let version = args
            .iter()
            .position(|arg| arg == "--version")
            .and_then(|i| args.get(i + 1))
            .map(String::as_str);
        let cancel = AtomicBool::new(false);
        match install::apply_upgrade(
            Path::new(package),
            Path::new(directory),
            version,
            &cancel,
            &|status: String| println!("{status}"),
        ) {
            Ok(summary) => println!("{summary}"),
            Err(error) => {
                eprintln!("HearClear: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--download-radio") {
        // 与旧设置程序的 `--download-radio <目录>` 兼容（CI 用它验证下载安装链路）：
        // 从 `<目录>/hearclear.json` 读资源目录配置（没有就按默认 GameSub），下载并安装电台库。
        let Some(target) = args.get(index + 1) else {
            eprintln!("Usage: hearclear-launcher --download-radio <mods directory>");
            std::process::exit(2);
        };
        let directory = PathBuf::from(target);
        let settings = Settings::read(&directory.join(SETTINGS_FILE)).unwrap_or_default();
        let root = settings.resource_root(&directory);
        let cache = directory.join("HearClear-downloads");
        let mut fetcher = net::Curl;
        let catalog = Catalog::check(&mut fetcher, Some(&directory));
        let Some(download) = catalog.get(Pack::Radio) else {
            eprintln!("HearClear: 发布源没有提供可校验的电台库。");
            std::process::exit(1);
        };
        let cancel = AtomicBool::new(false);
        let result = install::fetch(
            Pack::Radio,
            download,
            &cache,
            &root,
            hearclear::full_package::InstallMode::Full,
            &cancel,
            &|message: String| println!("{message}"),
            &|done: u64, total: u64| println!("{done} / {total}"),
        );
        match result {
            Ok(summary) => println!("{summary}"),
            Err(error) => {
                eprintln!("HearClear: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.iter().any(|arg| arg == "--install" || arg == "--install-subtitles") {
        let channel = args
            .iter()
            .position(|arg| arg == "--install")
            .and_then(|index| args.get(index + 1).cloned())
            .unwrap_or_else(|| "radio".to_owned());
        let settings = match serde_json::to_value(Settings::default()) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("{error}");
                return;
            }
        };
        let mut items = Vec::new();
        if args.iter().any(|arg| arg == "--install") {
            items.push(json!({ "kind": "library", "channel": channel }));
        }
        if args.iter().any(|arg| arg == "--install-subtitles") {
            items.push(json!({ "kind": "subtitles", "channel": "radio" }));
        }
        let cancel = AtomicBool::new(false);
        let result = install::install_selected(
            settings,
            &items,
            false,
            None,
            &|label: &str, text: &str| println!("[{label}] {text}"),
            &|label: &str, done: u64, total: u64| {
                if total > 0 {
                    println!("[{label}] {done}/{total}");
                }
            },
            &cancel,
        );
        match result {
            Ok(value) => println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default()),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    // 界面已经开着时不再多开：把旧窗口调到前台后直接退出。
    let Some(_single_instance) = acquire_single_instance() else {
        return;
    };
    tauri::Builder::default()
        .manage(CancelFlag::default())
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            save_settings,
            resource_status,
            preview_layout,
            check_updates,
            install_selected,
            cancel_install,
            check_app_update,
            launch_app_update,
            vicehook_status,
            install_vicehook,
            pick_path,
            channel_live,
            preview_frame
        ])
        .run(tauri::generate_context!())
        .expect("error while running HearClear launcher");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hc-launcher-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 主 crate 所在的 project 目录（含 HearClear-fonts/）。
    fn project_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn bootstrap_reads_real_defaults_and_derived_data() {
        let dir = temp_dir("defaults");
        let boot = load_bootstrap(&dir).unwrap();
        assert!(boot.load_error.is_none());
        assert_eq!(boot.settings["show_subtitles"], json!(true));
        assert_eq!(boot.bundled_version, "2026.12.7");
        assert_eq!(boot.settings["channel_hotkeys"][0], json!("Ctrl+Shift+1"));
        assert_eq!(
            boot.settings["subtitle_styles"]["police"]["offset_ms"],
            json!(1200)
        );
        // 默认色来自 Module::default_inks_for，不是前端写死的
        assert_eq!(boot.inks["persistent"]["dialogue"]["prefix"], "#F38DBD");
        assert_eq!(boot.inks["upstream"]["policeRadio"]["prefix"], "#DFB691");
        // 默认字号来自 HudPanel::place；静态与动态外观各一套
        assert!(boot.panel_defaults["persistent"]["dialogue"]["fontSize"].as_i64().unwrap() > 0);
        assert_eq!(boot.panel_defaults["persistent"]["policeStatus"]["fontSize"], json!(24));
        assert_eq!(boot.panel_defaults["persistent"]["policeStatus"]["headingSize"], json!(27));
        assert_eq!(boot.panel_defaults["upstream"]["policeStatus"]["fontSize"], json!(18));
        assert_eq!(boot.panel_defaults["upstream"]["policeStatus"]["prefixSize"], json!(17));
        assert_eq!(boot.panel_defaults["upstream"]["policeStatus"]["secondarySize"], json!(15));
        assert_eq!(boot.panel_defaults["upstream"]["policeStatus"]["headingSize"], json!(20));
        assert_eq!(boot.panel_defaults["upstream"]["policeRadio"]["fontSize"], json!(24));
        assert_eq!(boot.panel_defaults["upstream"]["policeRadio"]["secondarySize"], json!(19));
        // 歌词显示模式留空时按设置算出的实际模式（默认布局 → 滚动）
        assert_eq!(boot.lyrics_mode, "scroll");
    }

    #[test]
    fn save_roundtrip_writes_valid_hearclear_json() {
        let dir = temp_dir("roundtrip");
        let mut value = settings_json(&Settings::default()).unwrap();
        value["show_subtitles"] = json!(false);
        value["channel_hotkeys"][0] = json!("Ctrl+Alt+1");
        value["subtitle_styles"]["blocks"]["dialogue"]["letter_spacing"] = json!(3);

        let saved = write_settings(&dir, value).unwrap();
        assert_eq!(saved["channel_hotkeys"][0], json!("Ctrl+Alt+1"));

        let path = settings_path(&dir);
        assert!(path.exists(), "应当写出 hearclear.json");
        let reread = Settings::read(&path).unwrap();
        assert!(!reread.show_subtitles);
        assert_eq!(reread.channel_hotkeys()[0].unwrap().to_string(), "Ctrl+Alt+1");
        assert_eq!(reread.subtitle_styles.blocks.dialogue.letter_spacing, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_rejects_invalid_values() {
        let dir = temp_dir("invalid");
        let mut value = settings_json(&Settings::default()).unwrap();
        value["channel_hotkeys"][0] = json!("Ctrl+U+U");
        let error = write_settings(&dir, value).unwrap_err();
        assert!(!error.is_empty());
        assert!(!settings_path(&dir).exists(), "校验失败不应写盘");
    }

    #[test]
    fn resource_status_reports_missing_library_and_real_root() {
        let dir = temp_dir("resources");
        let settings = Settings::default();
        let status = resource_status_json(&dir, &settings);
        assert!(status["root"].as_str().unwrap().ends_with("GameSub"));
        for channel in ["radio", "music", "npc", "police"] {
            assert_eq!(status["channels"][channel]["installed"], json!(false));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_layout_returns_normalized_rectangles_for_all_modules() {
        let dir = temp_dir("preview");
        let settings = Settings::default();
        let layout = preview_layout_json(&dir, &settings);
        assert_eq!(layout["hasLayout"], json!(false));
        assert_eq!(layout["viewport"], json!([1920, 1080]));
        // 歌词模式：默认跟随布局；底部位置是单行横排。
        assert_eq!(layout["lyrics"]["position"], json!("follow-layout"));
        assert_eq!(layout["lyrics"]["mode"], json!("scroll"));
        let mut bottom = settings.clone();
        bottom.subtitle_styles.lyrics_position = hearclear::LyricsPosition::Bottom;
        let layout = preview_layout_json(&dir, &bottom);
        assert_eq!(layout["lyrics"]["position"], json!("bottom"));
        assert_eq!(layout["lyrics"]["mode"], json!("single-line"));
        let modules = &layout["modules"];
        for module in ["dialogue", "lyrics", "npc", "policeRadio", "policeStatus"] {
            let rect = &modules[module];
            let x = rect["x"].as_f64().unwrap();
            let y = rect["y"].as_f64().unwrap();
            let w = rect["width"].as_f64().unwrap();
            let h = rect["height"].as_f64().unwrap();
            assert!(x >= 0.0 && x <= 1.0 && y >= 0.0 && y <= 1.0, "{module}: {rect}");
            assert!(w > 0.0 && w <= 1.0 && h > 0.0 && h <= 1.0, "{module}: {rect}");
            assert!(rect["pxWidth"].as_i64().unwrap() > 0);
            assert!(rect["readoutY"].as_i64().unwrap() >= 0);
            assert!(rect["fontSize"].as_i64().unwrap() > 0);
            assert!(rect["paint"]["prefix"].is_object());
            assert!(rect["paint"]["body"]["opacity"].is_u64());
            assert!(rect["file"].is_null());
        }
        // 写入 position/size 后应体现在结果里（与旧设置程序写回同一组字段）
        let mut moved = settings.clone();
        moved.subtitle_styles.blocks.dialogue.position = Some(hearclear::HudPosition { x: 0.1, y: 0.2 });
        moved.subtitle_styles.blocks.dialogue.size = Some(hearclear::HudSize { width: 0.5, height: 0.25 });
        let layout = preview_layout_json(&dir, &moved);
        let dialogue = &layout["modules"]["dialogue"];
        assert!((dialogue["x"].as_f64().unwrap() - 0.1).abs() < 0.01);
        assert!((dialogue["width"].as_f64().unwrap() - 0.5).abs() < 0.01);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn font_options_include_bundled_fonts_and_auto_first() {
        let fonts = font_options(&project_dir());
        assert_eq!(fonts[0], AUTO_FONT_FAMILY);
        assert_eq!(fonts[1], DEFAULT_FONT_FAMILY);
        assert!(fonts.iter().any(|f| f == "Source Han Sans SC"));
        assert!(fonts.iter().any(|f| f == "Roboto Condensed"));
        let lowered: Vec<String> = fonts.iter().map(|f| f.to_lowercase()).collect();
        let mut unique = lowered.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(lowered.len(), unique.len(), "字体列表不应有重复项");
    }
}
