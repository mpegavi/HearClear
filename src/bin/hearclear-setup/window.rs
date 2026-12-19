use super::{
    app_update,
    layout_preview::LayoutPreview,
    preferences::{self, AppearancePage, PolicePage, Preferences, StylesPage},
    progress,
    release_catalog::{Catalog, SubtitleIndex, LIST_FRESHNESS},
    resources::{self, Pack},
    theme, ui,
};
use hearclear::{
    database_version::{
        installed_details, installed_version, DatabaseVersion, InstalledDetails, BUNDLED_VERSION,
    },
    radio::Channel,
    release_catalog::{Download, Source},
    runtime_status::{ChannelStatus, Report},
    Channels, NpcMode, Result, Settings,
};
use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr::null,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::CREATE_NO_WINDOW},
        UI::{
            Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODT_COMBOBOX},
            Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE},
            Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("HearClearSetup");
const TITLE: *const u16 = w!("HearClear 设置");
const DOWNLOAD: usize = 100;
const CLOSE: usize = 101;
const OPEN_RESOURCES: usize = 111;
const SUBTITLES_TAB: usize = 102;
const DOWNLOADS_TAB: usize = 103;
const CHANNELS_TAB: usize = 104;
const REFRESH_RELEASES: usize = 105;
const STYLES_TAB: usize = 106;
const POSITION_TAB: usize = 107;
const RESET_POSITIONS: usize = 108;
const APPEARANCE_TAB: usize = 109;
const POLICE_TAB: usize = 110;
/// 「关于」页（112、113 是这一组里空着的编号）。
const ABOUT_TAB: usize = 112;
const ABOUT_CHECK: usize = 113;
/// NPC 对白模式的下拉框。给它一个真实的控件号，模式一变就能收到通知，
/// 把「补全模式的额外首句探测」这个复选框跟着启用或停用。
const NPC_MODE_COMBO: usize = 114;
/// 资源库复选框的控件 ID 起点。必须避开 100–119（标签页、关闭、下载等）。
const PACK_BASE: usize = 120;
/// 增量更新包那一行（`PACK_BASE + 4`，避开 100–119）。
const UPGRADE: usize = PACK_BASE + 4;
/// 独立字幕语言包那一行（`PACK_BASE + 5`）。
const SUBTITLES_UPDATE: usize = PACK_BASE + 5;
const CHECKED: usize = 1;
const COMPACT_WINDOW: [i32; 2] = [580, 580];
const POSITION_WINDOW: [i32; 2] = [880, 725];
const CHANNEL_NAMES: [&str; Channel::ALL.len()] =
    ["电台与播客", "音乐歌词", "NPC 对白", "警频播报"];
const CHANNEL_HINT: &str = "勾选设置默认开关。「游戏内状态」会跟随游戏内的快捷键刷新。";

enum Update {
    Status(String),
    /// 下载进度：已完成字节、总量（0 表示总量未知）。
    Progress(u64, u64),
    Installed(Pack),
    Upgraded,
    SubtitlesDone,
    Finished(Result<String>),
}

struct Job {
    updates: mpsc::Receiver<Update>,
    cancel: Arc<AtomicBool>,
}

/// 「检查新版本」跑在后台线程里，消息走这里回主线程。
enum AppUpdate {
    Status(String),
    /// 下载进度：已完成字节、总量（0 表示总量未知）。
    Progress(u64, u64),
    Done(std::result::Result<String, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Preferences,
    Styles,
    Appearance,
    Police,
    Position,
    Channels,
    Downloads,
    About,
}

struct SetupWindow {
    hwnd: HWND,
    directory: PathBuf,
    preferences: Preferences,
    styles: StylesPage,
    styles_tab: HWND,
    appearance: AppearancePage,
    appearance_tab: HWND,
    police: PolicePage,
    police_tab: HWND,
    preview: LayoutPreview,
    position_tab: HWND,
    position_window: [i32; 2],
    position_hint: HWND,
    position_readout: HWND,
    reset_positions: HWND,
    preferences_status: HWND,
    apply: HWND,
    subtitles_tab: HWND,
    downloads_tab: HWND,
    about_tab: HWND,
    about_controls: [HWND; 7],
    channels_tab: HWND,
    page: Page,
    channel_checks: [HWND; 4],
    channel_hotkeys: [HWND; Channel::ALL.len()],
    channel_status: [HWND; 4],
    channel_live: [HWND; 4],
    channel_labels: [Option<ChannelStatus>; 4],
    channel_live_labels: [&'static str; 4],
    channel_note: String,
    channel_labels_and_hint: [HWND; 5],
    steady_lyrics: HWND,
    media_stereo_filter: HWND,
    npc_mode_hint: HWND,
    npc_mode: HWND,
    /// 补全模式的额外首句探测（实验开关）。
    npc_completion_startup: HWND,
    next_status: Instant,
    language: String,
    download_controls: [HWND; 23],
    channel_groups: [HWND; 2],
    download_hint: HWND,
    download_selection: HWND,
    refresh_releases: HWND,
    catalog: Option<Catalog>,
    /// 独立字幕语言包索引；数据库目录和它可以分别成功或失败。
    subtitle_catalog: Option<SubtitleIndex>,
    subtitle_error: Option<String>,
    catalog_lookup: Option<mpsc::Receiver<(Catalog, std::result::Result<SubtitleIndex, String>)>>,
    catalog_checked: Option<Instant>,
    resource_label: HWND,
    resource_dir: PathBuf,
    download_dir: PathBuf,
    packs: [HWND; 4],
    /// 每个识别库复选框右侧的状态文字（已装 / 可更新 / 体积）。
    pack_status: [HWND; 4],
    upgrade: HWND,
    upgrade_status: HWND,
    subtitles_update: HWND,
    subtitle_status: HWND,
    status: HWND,
    download: HWND,
    close: HWND,
    /// 「资源下载」页的进度条：整包与增量包共用一条。
    download_progress: HWND,
    /// 「关于」页的进度条：更新包下载时用。
    about_progress: HWND,
    job: Option<Job>,
    update_lookup: Option<mpsc::Receiver<AppUpdate>>,
    /// 更新已备好：等当前下载收尾后就退出窗口。
    exit_when_idle: bool,
}

pub fn open() -> Result<()> {
    let running = unsafe { FindWindowW(CLASS, null()) };
    if running != 0 {
        unsafe {
            ShowWindow(running, SW_RESTORE);
            SetForegroundWindow(running);
        }
        return Ok(());
    }
    ui::init();
    // 配色与控件外观要先就位：窗口类的背景刷从这里取，控件样式按它切换。
    theme::install();
    let exe = std::env::current_exe()?;
    let directory = exe.parent().ok_or("找不到程序所在目录")?;
    hearclear::initialize_hud_fonts(directory);
    let settings = Settings::read(&directory.join("hearclear.json"))?;
    let module = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: module,
        hbrBackground: theme::background_brush(),
        lpszClassName: CLASS,
        hCursor: unsafe { LoadCursorW(0, IDC_ARROW) },
        ..unsafe { zeroed() }
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS,
            TITLE,
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ui::scale(COMPACT_WINDOW[0]),
            ui::scale(COMPACT_WINDOW[1]),
            0,
            0,
            module,
            null(),
        )
    };
    if hwnd == 0 {
        return Err(std::io::Error::last_os_error().into());
    }

    let state = Box::new(RefCell::new(SetupWindow::create(
        hwnd,
        module,
        directory.to_owned(),
        &settings,
    )?));
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (&*state as *const RefCell<SetupWindow>) as isize,
        );
        if SetTimer(hwnd, 1, 100, None) == 0 {
            DestroyWindow(hwnd);
            return Err(std::io::Error::last_os_error().into());
        }
        // 控件都建好之后再套主题，标题栏也一起换成深色。
        theme::apply(hwnd);
        ShowWindow(hwnd, SW_SHOW);
    }
    loop {
        let mut message = unsafe { zeroed() };
        match unsafe { GetMessageW(&mut message, 0, 0, 0) } {
            -1 => {
                unsafe { DestroyWindow(hwnd) };
                return Err(std::io::Error::last_os_error().into());
            }
            0 => return Ok(()),
            _ => {
                let recording_hotkey = matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                    && state.borrow().is_hotkey_input(message.hwnd);
                if recording_hotkey && preferences::capture_hotkey(&message) {
                    continue;
                }
                // Esc 直接关窗：IsDialogMessage 不会把 Esc 送回父窗口；录快捷键时上面已拦截。
                if message.message == WM_KEYDOWN && message.wParam == VK_ESCAPE as WPARAM {
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                    continue;
                }
                unsafe {
                    if IsDialogMessageW(hwnd, &message) == 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }
}

impl SetupWindow {
    fn create(
        hwnd: HWND,
        module: HINSTANCE,
        directory: PathBuf,
        settings: &Settings,
    ) -> Result<Self> {
        let text =
            |bounds, content: &str| control(hwnd, module, w!("STATIC"), 0, bounds, 0, content);
        // 分组只写一行标题，不再用 `BS_GROUPBOX` 画框：深色底上一圈描边
        // 就是一块灰纸，标题加留白反而更干净。
        let group = |bounds: [i32; 4], content: &str| {
            text([bounds[0], bounds[1], bounds[2].min(320), 18], content)
        };
        let button = |bounds, id, content: &str| {
            control(hwnd, module, w!("BUTTON"), WS_TABSTOP, bounds, id, content)
        };
        let tab = |bounds, id, content: &str| {
            control(
                hwnd,
                module,
                w!("BUTTON"),
                WS_TABSTOP | (BS_RADIOBUTTON | BS_PUSHLIKE) as u32,
                bounds,
                id,
                content,
            )
        };
        // 八个页签平分第一行（580 宽的客户区，右侧留一点余量）。
        let subtitles_tab = tab([20, 17, 52, 29], SUBTITLES_TAB, "通用")?;
        let channels_tab = tab([76, 17, 64, 29], CHANNELS_TAB, "频道状态")?;
        let styles_tab = tab([144, 17, 66, 29], STYLES_TAB, "字体与同步")?;
        let appearance_tab = tab([214, 17, 66, 29], APPEARANCE_TAB, "配色与字号")?;
        let police_tab = tab([284, 17, 72, 29], POLICE_TAB, "警频与警情")?;
        let position_tab = tab([360, 17, 62, 29], POSITION_TAB, "位置预览")?;
        let downloads_tab = tab([426, 17, 62, 29], DOWNLOADS_TAB, "资源下载")?;
        let about_tab = tab([492, 17, 44, 29], ABOUT_TAB, "关于")?;
        let about_name = text([20, 62, 521, 24], "HearClear")?;
        let about_version = text(
            [20, 90, 521, 22],
            &format!(
                "版本 {}（Windows 64 位）　内置语音库 {BUNDLED_VERSION}",
                env!("CARGO_PKG_VERSION")
            ),
        )?;
        let about_body = text(
            [20, 122, 521, 150],
            "它把游戏里的电台与播客、音乐歌词、NPC 对白和警频播报实时识别成字幕，显示在屏幕上；\
警频播报可以同时上屏多条，也可以另附一张警情卡（追捕 / 区域警戒 / 目标特征 / 载具）。\r\n\r\n\
字幕库在「资源下载」页安装与更新；\
程序本身有新版本时，点下面的「检查新版本」即可下载并自动替换。",
        )?;
        let about_links = text(
            [20, 288, 521, 88],
            "下载与更新：github.com/mpegavi/hearclear-mods\r\n\
许可：见随附 LICENSE、THIRD_PARTY.md 与 licenses/ 目录。\r\n\
字幕数据：© Veyra-LocalizationPlus 各贡献者。",
        )?;
        let about_check = button([20, 406, 140, 28], ABOUT_CHECK, "检查新版本")?;
        let about_status = text([170, 400, 354, 40], "")?;
        // 更新包下载时，这条进度条显示它有多大、下了多少。
        let about_progress = progress::create(hwnd, module, [20, 452, 521, 8])?;
        let about_controls = [
            about_name,
            about_version,
            about_body,
            about_links,
            about_check,
            about_status,
            about_progress,
        ];
        let styles = StylesPage::create(hwnd, module, settings, &directory)?;
        let appearance = AppearancePage::create(hwnd, module, settings, &directory)?;
        let police = PolicePage::create(hwnd, module, &settings.subtitle_styles)?;
        let form = Preferences::create(hwnd, module, settings, &directory)?;
        let position_hint = text(
            [20, 56, 521, 37],
            "拖动字幕移动。拖右边或下边改变宽高，右下角可一起调。空格选区，方向键微调。",
        )?;
        ui::mark_dim(position_hint);
        let position_readout = text([169, 413, 363, 23], "")?;
        let preview = LayoutPreview::create(hwnd, module, settings, position_readout)?;
        let reset_positions = button([20, 408, 133, 28], RESET_POSITIONS, "重置位置与大小")?;
        let preferences_status = text(
            [20, 456, 521, 28],
            "显示设置即时生效。更换目录或数据库语言后重启游戏。",
        )?;

        // 第二组整体上移 15 px：「额外首句探测」复选框底边 450，
        // 让出底部状态行（456）的位置，不再和它叠在一起。
        let channel_groups = [
            group([20, 54, 521, 258], "频道")?,
            group([20, 312, 521, 147], "其他显示选项")?,
        ];
        let channel_hint = text([34, 76, 493, 38], CHANNEL_HINT)?;
        let default_display_heading = text([34, 118, 110, 22], "默认开启")?;
        let channel_hotkey_heading = text([149, 118, 128, 22], "切换快捷键")?;
        let channel_status_heading = text([288, 118, 103, 22], "资源状态")?;
        let channel_live_heading = text([396, 118, 120, 22], "游戏内状态")?;
        let checkbox = |bounds, title: &str, value| -> Result<HWND> {
            let handle = control(
                hwnd,
                module,
                w!("BUTTON"),
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                bounds,
                0,
                title,
            )?;
            preferences::set_checked(handle, value);
            Ok(handle)
        };
        let mut channel_checks = [0; 4];
        let mut channel_hotkeys = [0; Channel::ALL.len()];
        let mut channel_status = [0; 4];
        let mut channel_live = [0; 4];
        let shortcuts = settings.channel_hotkeys();
        for (i, channel) in Channel::ALL.into_iter().enumerate() {
            let y = 147 + 44 * i as i32;
            channel_checks[i] = checkbox(
                [34, y, 110, 28],
                CHANNEL_NAMES[i],
                settings.channels.enabled(channel),
            )?;
            channel_hotkeys[i] =
                preferences::hotkey_input(hwnd, module, [149, y, 128, 25], shortcuts[i])?;
            channel_status[i] = text([288, y + 4, 103, 22], "")?;
            channel_live[i] = text([396, y + 4, 120, 22], "")?;
        }
        let steady_lyrics = checkbox(
            [34, 334, 493, 26],
            "减少歌词动态效果（换句时直接切换）",
            settings.steady_lyrics,
        )?;
        let media_stereo_filter = checkbox(
            [34, 364, 493, 26],
            "左右声道音量相差超过 8 分贝时，隐藏车外电台以及耳机外的播客和歌词",
            settings.media_stereo_filter,
        )?;
        let npc_mode_hint = text([34, 397, 110, 22], "NPC 对白模式")?;
        let npc_mode = preferences::dropdown(
            hwnd,
            module,
            [149, 396, 377, 60],
            &[
                "补全下一句（听不清时按对白目录补）",
                "只显示有音频依据的句子（可能漏句）",
            ],
            usize::from(settings.npc_mode == NpcMode::Precision),
            NPC_MODE_COMBO,
        )?;

        // 补全模式的额外首句探测（实验）：多派一条 125 ms 的首句搜索，
        // 代价是一点 CPU 与后台查询量，收益是「先说一句」的对白也能被听见。
        let npc_completion_startup = checkbox(
            [34, 424, 493, 26],
            "补全模式：额外首句探测（实验，会多占一点系统资源）",
            settings.npc_completion_startup,
        )?;

        // 顶部那一行只显示查到的最新版本；说明和结果各有各的位置，
        // 检查更新完成后不会把操作说明冲掉。
        let download_hint = text([20, 58, 521, 22], "正在检查更新…")?;
        ui::mark_dim(download_hint);
        // 资源关系分三层说明：① 基础识别库（按频道独立）→
        // ② 只服务警频的增量补丁 → ③ 跨频道的独立字幕语言包。
        // 每组的标题直接写出依赖关系，不再把两组用途不同的事混成「附加更新」。
        let section_packs = text(
            [20, 81, 521, 20],
            "① 识别库 · 四个频道各自独立（声纹、索引和默认字幕，装好才能识别）",
        )?;
        let mut packs = [0; 4];
        // 每行左侧是复选框（只写包名），右侧单独一块状态文字：已装版本、可更新版本、
        // 体积。全塞进复选框里会变成一条读不完的长句，也分不清哪部分是可点的。
        let mut pack_status = [0; 4];
        for (index, pack) in Pack::ALL.into_iter().enumerate() {
            let y = 103 + 26 * index as i32;
            packs[index] = control(
                hwnd,
                module,
                w!("BUTTON"),
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                [20, y, 154, 24],
                // 从 120 起编号：110 已经是 POLICE_TAB，若资源库复选框也用 110，
                // 在「资源下载」页点第一个复选框会命中 `(POLICE_TAB, BN_CLICKED)`
                // 而跳到「警频与警情」页。
                PACK_BASE + index,
                pack.label(),
            )?;
            pack_status[index] = text([178, y + 2, 363, 22], "")?;
            ui::mark_dim(pack_status[index]);
        }
        let section_upgrade = text(
            [20, 210, 521, 20],
            "② 警频播报增量补丁 · 只升级警频识别库（不是程序更新；需先装警频播报）",
        )?;
        // 增量补丁只服务警频识别库，必须已有或同批安装警频完整库。
        let upgrade_y = 232;
        let upgrade = control(
            hwnd,
            module,
            w!("BUTTON"),
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            [20, upgrade_y, 154, 24],
            UPGRADE,
            "警频播报增量补丁",
        )?;
        let upgrade_status = text([178, upgrade_y + 2, 363, 22], "")?;
        ui::mark_dim(upgrade_status);
        // 字幕语言包是独立于识别库的 drop-in 语言库：识别库已经是新版本时，
        // 只补字幕不用重下整库；旧识别库的音频修订不匹配会显示为不可用。
        let section_subtitles = text(
            [20, 261, 521, 20],
            "③ 字幕语言包 · 只换字幕文字，需要的识别库会一起安装",
        )?;
        let subtitles_update = control(
            hwnd,
            module,
            w!("BUTTON"),
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            [20, 283, 240, 24],
            SUBTITLES_UPDATE,
            &format!("更新字幕语言包（{}）", language_label(&settings.language)),
        )?;
        // 两行：第一行是汇总（可更新项数/大小或当前状态），第二行按识别库分组
        // 列出每个频道的字幕状态；完整内容由 resources::subtitle_status_text +
        // resources::subtitle_channel_text 生成。
        let subtitle_status = text([36, 307, 505, 40], "")?;
        ui::mark_dim(subtitle_status);
        let resource_dir = settings.resource_root(&directory);
        let resource_label = text(
            [20, 350, 390, 30],
            &format!("资源目录：{}", resource_dir.display()),
        )?;
        let open_resources = button([416, 353, 125, 24], OPEN_RESOURCES, "打开资源目录")?;
        let status = text([20, 383, 521, 56], "")?;
        // 整包、增量包与字幕语言包共用这一条进度条：下载时看它一点点长满，装完就清空。
        let download_progress = progress::create(hwnd, module, [20, 442, 521, 10])?;
        let download_selection = text([20, 460, 521, 24], "")?;
        let apply = button([301, 492, 125, 30], preferences::SAVE, "保存设置")?;
        let download = button([301, 492, 125, 30], DOWNLOAD, "下载并安装所选")?;
        let refresh_releases = button([20, 492, 125, 30], REFRESH_RELEASES, "检查更新")?;
        let close = button([436, 492, 105, 30], CLOSE, "关闭")?;
        let mut state = Self {
            hwnd,
            directory: directory.clone(),
            preferences: form,
            styles,
            styles_tab,
            appearance,
            appearance_tab,
            police,
            police_tab,
            preview,
            position_tab,
            position_window: POSITION_WINDOW,
            position_hint,
            position_readout,
            reset_positions,
            preferences_status,
            apply,
            subtitles_tab,
            downloads_tab,
            about_tab,
            about_controls,
            channels_tab,
            page: Page::Preferences,
            channel_checks,
            channel_hotkeys,
            channel_status,
            channel_live,
            channel_labels: [None; 4],
            channel_live_labels: [""; 4],
            channel_note: CHANNEL_HINT.into(),
            channel_groups,
            channel_labels_and_hint: [
                channel_hint,
                default_display_heading,
                channel_hotkey_heading,
                channel_status_heading,
                channel_live_heading,
            ],
            steady_lyrics,
            media_stereo_filter,
            npc_mode_hint,
            npc_mode,
            npc_completion_startup,
            next_status: Instant::now(),
            language: settings.language.clone(),
            download_hint,
            download_selection,
            refresh_releases,
            catalog: None,
            subtitle_catalog: None,
            subtitle_error: None,
            catalog_lookup: None,
            catalog_checked: None,
            download_controls: [
                download_hint,
                section_packs,
                packs[0],
                packs[1],
                packs[2],
                packs[3],
                pack_status[0],
                pack_status[1],
                pack_status[2],
                pack_status[3],
                section_upgrade,
                upgrade,
                upgrade_status,
                section_subtitles,
                subtitles_update,
                subtitle_status,
                resource_label,
                open_resources,
                download_selection,
                status,
                download,
                refresh_releases,
                download_progress,
            ],
            resource_label,
            resource_dir,
            download_dir: directory.join("HearClear-downloads"),
            packs,
            pack_status,
            upgrade,
            upgrade_status,
            subtitles_update,
            subtitle_status,
            status,
            download,
            close,
            download_progress,
            about_progress,
            job: None,
            update_lookup: None,
            exit_when_idle: false,
        };
        state.show_page(Page::Preferences);
        state.sync_npc_completion_startup();
        Ok(state)
    }

    /// 「补全模式的额外首句探测」只对补全模式有意义：切到「只显示有音频依据的
    /// 句子」时把它停用，但不动它的勾选状态——切回来还能接着用，保存也不会
    /// 把用户之前的选择静默抹掉。
    fn sync_npc_completion_startup(&self) {
        let completion = preferences::current(self.npc_mode) == 0;
        unsafe { EnableWindow(self.npc_completion_startup, i32::from(completion)) };
    }

    fn show_page(&mut self, page: Page) {
        if self.job.is_some() {
            return;
        }
        if (self.page == Page::Position) != (page == Page::Position) {
            self.resize_position_page(page == Page::Position);
        }
        self.page = page;
        preferences::set_checked(self.subtitles_tab, page == Page::Preferences);
        preferences::set_checked(self.channels_tab, page == Page::Channels);
        preferences::set_checked(self.downloads_tab, page == Page::Downloads);
        preferences::set_checked(self.about_tab, page == Page::About);
        self.preferences.show(page == Page::Preferences);
        preferences::set_checked(self.styles_tab, page == Page::Styles);
        self.styles.show(page == Page::Styles);
        if page == Page::Styles {
            self.styles
                .refresh_defaults(self.preferences.display_mode());
            self.styles.repaint();
        }
        preferences::set_checked(self.appearance_tab, page == Page::Appearance);
        self.appearance.show(page == Page::Appearance);
        if page == Page::Appearance {
            let mut styles = self.styles.preview_values();
            let _ = self.police.apply(&mut styles);
            if self.appearance.apply(&mut styles).is_ok() {
                let (settings, layout) = self.preferences.preview_settings(&self.directory, styles);
                self.appearance.fill(&settings, layout.as_ref());
            }
            self.appearance.repaint();
        }
        preferences::set_checked(self.police_tab, page == Page::Police);
        self.police.sync_style();
        self.police.show(page == Page::Police);
        preferences::set_checked(self.position_tab, page == Page::Position);
        let show =
            |hwnd, visible| unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        if page == Page::Position {
            let mut styles = self
                .styles
                .values()
                .unwrap_or_else(|_| self.styles.preview_values());
            let _ = self.police.apply(&mut styles);
            if let Err(error) = self.appearance.apply(&mut styles) {
                set_text(
                    self.preferences_status,
                    &format!("请检查「配色与字号」。{error}"),
                );
            }
            let (settings, layout) = self.preferences.preview_settings(&self.directory, styles);
            let viewport = Report::running(&self.directory).and_then(|report| report.viewport);
            self.preview.refresh(settings, layout, viewport);
        }
        for hwnd in [
            self.position_hint,
            self.preview.hwnd,
            self.reset_positions,
            self.position_readout,
        ] {
            show(hwnd, page == Page::Position);
        }
        for hwnd in self.download_controls {
            show(hwnd, page == Page::Downloads);
        }
        for hwnd in self.about_controls {
            show(hwnd, page == Page::About);
        }
        for hwnd in self
            .channel_checks
            .into_iter()
            .chain(self.channel_hotkeys)
            .chain(self.channel_status)
            .chain(self.channel_live)
            .chain(self.channel_groups)
            .chain(self.channel_labels_and_hint)
            .chain([
                self.steady_lyrics,
                self.media_stereo_filter,
                self.npc_mode_hint,
                self.npc_mode,
                self.npc_completion_startup,
            ])
        {
            show(hwnd, page == Page::Channels);
        }
        for hwnd in [self.apply, self.preferences_status] {
            // 保存/取消对「资源下载」和「关于」两页没有意义。
            show(hwnd, page != Page::Downloads && page != Page::About);
        }
        if page == Page::Channels {
            self.refresh_channels();
        } else if page == Page::Downloads {
            if self
                .catalog_checked
                .is_none_or(|time| time.elapsed() >= LIST_FRESHNESS)
            {
                self.check_catalog();
            } else {
                self.refresh_download_options();
            }
        }
    }

    /// 「关于」页的「检查新版本」：读公开更新源，有新版本就下载、展开、起替换脚本。
    ///
    /// 下载在后台线程里跑，界面不会卡住；结果由 `poll_app_update` 取回来。
    fn check_app_update(&mut self) {
        if self.update_lookup.is_some() {
            return;
        }
        let status = self.about_controls[5];
        let Some(exe_dir) = exe_dir() else {
            set_text(status, "找不到程序所在目录。");
            return;
        };
        set_text(status, "正在检查新版本…");
        progress::clear(self.about_progress);
        let (sender, receiver) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        match thread::Builder::new()
            .name("HearClear app update".into())
            .spawn(move || {
                let result = app_update::check_and_prepare(
                    &exe_dir,
                    &cancel,
                    &|line| {
                        let _ = sender.send(AppUpdate::Status(line));
                    },
                    &|done, total| {
                        let _ = sender.send(AppUpdate::Progress(done, total));
                    },
                );
                let _ = sender.send(AppUpdate::Done(result.map_err(|error| error.to_string())));
            }) {
            Ok(_) => self.update_lookup = Some(receiver),
            Err(error) => set_text(status, &format!("无法检查新版本：{error}")),
        }
    }

    /// 取回后台的更新结果；备好了就存盘、退出、让脚本覆盖文件后重启。
    fn poll_app_update(&mut self) {
        let Some(receiver) = &self.update_lookup else {
            return;
        };
        let status = self.about_controls[5];
        let mut done: Option<std::result::Result<String, String>> = None;
        loop {
            match receiver.try_recv() {
                Ok(AppUpdate::Status(line)) => {
                    set_text(status, &line);
                    continue;
                }
                Ok(AppUpdate::Progress(done, total)) => {
                    progress::set(self.about_progress, done, total);
                    continue;
                }
                Ok(AppUpdate::Done(result)) => {
                    done = Some(result);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        self.update_lookup = None;
        // 无论成没成，这条进度条都不再需要了。
        progress::clear(self.about_progress);
        match done {
            Some(Ok(version)) if version.is_empty() => set_text(
                status,
                &format!("已经是最新版本（{}）。", app_update::CURRENT),
            ),
            Some(Ok(version)) => self.install_app_update(&version),
            Some(Err(error)) => set_text(status, &error),
            None => set_text(status, "版本检查意外退出，可以再点一次。"),
        }
    }

    /// 更新包已经备好：先把设置存盘，再关掉程序，替换脚本接手覆盖并重启。
    fn install_app_update(&mut self, version: &str) {
        let Some(exe_dir) = exe_dir() else {
            set_text(self.about_controls[5], "找不到程序所在目录。");
            return;
        };
        // 更新前先存盘；存不下就不替换程序，免得把没保存的设置连同旧程序一起丢掉。
        if !self.save() {
            set_text(
                self.about_controls[5],
                "设置没有保存成功，已暂停更新。请先到其他页面检查输入再试。",
            );
            return;
        }
        let note = format!("v{version} 已下载完成，正在关闭程序并安装…");
        launch_replace(&exe_dir, self.hwnd, self.about_controls[5], &note);
    }

    fn resize_position_page(&mut self, expanded: bool) {
        // position_window 记的是设计稿尺寸，交给系统前先换算成屏幕像素。
        let [mut width, mut height] = if expanded {
            ui::scale_size(self.position_window)
        } else {
            ui::scale_size(COMPACT_WINDOW)
        };
        let mut current: RECT = unsafe { zeroed() };
        if unsafe { GetWindowRect(self.hwnd, &mut current) } == 0 {
            return;
        }
        if !expanded {
            // 收起时记住展开态的窗口尺寸，换回设计稿单位保存。
            self.position_window = [
                ui::unscale(current.right - current.left),
                ui::unscale(current.bottom - current.top),
            ];
        }
        let (mut x, mut y) = (current.left, current.top);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..unsafe { zeroed() }
        };
        let nearest = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if nearest != 0 && unsafe { GetMonitorInfoW(nearest, &mut monitor) } != 0 {
            let work = monitor.rcWork;
            width = width.min(work.right - work.left);
            height = height.min(work.bottom - work.top);
            x = x.clamp(work.left, work.right - width);
            y = y.clamp(work.top, work.bottom - height);
        }
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE) as u32;
            let style = if expanded {
                style | WS_THICKFRAME
            } else {
                style & !WS_THICKFRAME
            };
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, style as isize);
            SetWindowPos(
                self.hwnd,
                0,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        self.layout_position_page(expanded);
    }

    fn layout_position_page(&self, expanded: bool) {
        let move_control = |hwnd: HWND, bounds: [i32; 4]| {
            let [x, y, w, h] = ui::scale_bounds(bounds);
            unsafe { MoveWindow(hwnd, x, y, w, h, 1) }
        };
        if !expanded {
            move_control(self.apply, [301, 492, 125, 30]);
            move_control(self.close, [436, 492, 105, 30]);
            move_control(self.preferences_status, [20, 456, 521, 28]);
            return;
        }
        let mut client: RECT = unsafe { zeroed() };
        if unsafe { GetClientRect(self.hwnd, &mut client) } != 0 {
            // 客户区是屏幕像素，换回设计稿单位再排版。
            let client_width = ui::unscale(client.right);
            let client_height = ui::unscale(client.bottom);
            let right = (client_width - 20).max(250);
            let canvas = [(right - 20).max(1), (client_height - 235).max(80)];
            self.preview.resize(canvas);
            let canvas_end = 106 + canvas[1];
            move_control(self.reset_positions, [20, canvas_end + 10, 133, 28]);
            move_control(
                self.position_readout,
                [169, canvas_end + 14, (right - 169).max(1), 23],
            );
            move_control(self.position_hint, [20, 64, canvas[0], 37]);
            move_control(
                self.preferences_status,
                [20, client_height - 77, canvas[0], 29],
            );
            move_control(self.apply, [right - 240, client_height - 46, 125, 30]);
            move_control(self.close, [right - 105, client_height - 46, 105, 30]);
        }
    }

    fn is_hotkey_input(&self, input: HWND) -> bool {
        self.preferences.is_hotkey_input(input) || self.channel_hotkeys.contains(&input)
    }

    /// 父窗口自绘：颜色色块（`AppearancePage`）与字体下拉列表/预览行（`StylesPage`）。
    fn draw_item(&self, lparam: LPARAM) -> bool {
        let Some(item) = (unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }) else {
            return false;
        };
        self.styles.draw_item(item) || self.appearance.draw_item(item)
    }

    fn check_catalog(&mut self) {
        if self.catalog_lookup.is_some() || self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cache = self.resource_dir.clone();
        match thread::Builder::new()
            .name("HearClear database releases".into())
            .spawn(move || {
                let catalog = super::release_catalog::check(Some(&cache));
                let subtitles = super::release_catalog::subtitle_index();
                let _ = sender.send((catalog, subtitles));
            }) {
            Ok(_) => {
                self.catalog_lookup = Some(receiver);
                set_text(self.download_hint, "正在检查更新…");
                set_text(self.status, "");
                self.refresh_download_options();
            }
            Err(error) => {
                set_text(self.download_hint, "暂时无法检查更新");
                set_text(self.status, &format!("无法检查更新：{error}"));
                self.refresh_download_options();
            }
        }
    }

    fn poll_catalog(&mut self) {
        let Some(receiver) = &self.catalog_lookup else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        self.catalog_lookup = None;
        self.catalog_checked = Some(Instant::now());
        match result {
            Some((catalog, subtitles)) => {
                let label = if catalog.offline {
                    "离线备用版本"
                } else if catalog.cached {
                    "上次查到的版本"
                } else {
                    "识别库最新版本"
                };
                let music_installed = installed_version(&self.resource_dir, Channel::Music)
                    .ok()
                    .flatten();
                let music_missing_mission = music_installed.is_some()
                    && !hearclear::subtitle_updates::music_features(
                        &self.resource_dir,
                        &self.language,
                    )
                    .mission_lyrics;
                let music_update_available = music_installed
                    .zip(catalog.get(Pack::Music).map(|item| item.version))
                    .is_some_and(|(current, latest)| current < latest);
                let note = if music_missing_mission && music_update_available {
                    "当前音乐库不含剧情歌曲；请先勾选「音乐歌词」更新识别库，再用「字幕语言包」补齐剧情歌词。"
                } else if music_missing_mission {
                    "当前音乐库不含剧情歌曲；现有数据库包不含剧情识别数据，仅更新字幕语言包无法补齐。"
                } else {
                    "识别库是各频道的基础；装好后在游戏里关掉再打开该频道即可。警频解包建议预留 12 GB。"
                };
                // 这一行只讲「查到的目录是哪一份、这一版哪天发的」；操作说明和
                // 检查结果放在下面的状态区，免得刷新时互相覆盖。
                let published = catalog
                    .packages
                    .iter()
                    .flatten()
                    .filter(|item| matches!(item.source, Source::Independent))
                    .filter_map(|item| item.published.as_deref())
                    .max();
                let mut hint = format!("{label} {}", catalog.newest);
                if let Some(date) = published {
                    use std::fmt::Write;
                    let _ = write!(hint, " · 上传 {date}");
                }
                let bundle_offer =
                    catalog
                        .packages
                        .iter()
                        .flatten()
                        .find_map(|item| match &item.source {
                            Source::Bundle { tag, .. } => {
                                Some((tag.as_str(), item.published.as_deref()))
                            }
                            Source::Independent => None,
                        });
                if let (Some((tag, bundle_date)), Some(bundle)) =
                    (bundle_offer, catalog.bundle.as_ref())
                {
                    use std::fmt::Write;
                    let date = bundle_date.or(bundle.published.as_deref());
                    let _ = write!(hint, "；完整包 {tag}");
                    if let Some(date) = date {
                        let _ = write!(hint, " · 上传 {date}");
                    }
                }
                set_text(self.download_hint, &hint);
                let mut status = String::new();
                if let Some(explanation) = catalog.status.as_deref() {
                    if !explanation.is_empty() {
                        status.push_str(explanation);
                        status.push('\n');
                    }
                }
                let bundle_parts: Vec<String> = Pack::ALL
                    .into_iter()
                    .filter_map(|pack| {
                        let item = catalog.get(pack)?;
                        matches!(item.source, Source::Bundle { .. }).then(|| match item.size {
                            Some(size) => {
                                format!("{}（约 {}）", pack.label(), resources::size_text(size))
                            }
                            None => pack.label().to_owned(),
                        })
                    })
                    .collect();
                if !bundle_parts.is_empty() {
                    let tag = catalog
                        .bundle
                        .as_ref()
                        .map_or("完整版", |bundle| bundle.tag.as_str());
                    status.push_str(&format!(
                        "完整包 {tag} 提供更新的{}：只按需提取识别资源，不用下载整个程序。\n",
                        bundle_parts.join("、")
                    ));
                }
                status.push_str(note);
                set_text(self.status, &status);
                self.catalog = Some(catalog);
                match subtitles {
                    Ok(index) => {
                        self.subtitle_catalog = Some(index);
                        self.subtitle_error = None;
                    }
                    Err(error) => {
                        self.subtitle_catalog = None;
                        self.subtitle_error = Some(error);
                    }
                }
            }
            None => {
                set_text(self.download_hint, "版本查询未完成，可以重新检查更新。");
                set_text(self.status, "版本查询意外退出。");
                self.subtitle_catalog = None;
                self.subtitle_error = Some("字幕语言包查询意外退出。".into());
            }
        }
        self.refresh_download_options();
    }

    fn subtitle_plan(&self) -> Vec<hearclear::subtitle_updates::Survey> {
        let Some(index) = &self.subtitle_catalog else {
            return Vec::new();
        };
        hearclear::subtitle_updates::survey(&self.resource_dir, &self.language, index)
    }

    /// 字幕语言包要装进某个频道、但该频道的识别库还没装或需要更新时，
    /// 列出目录里当前可以一起安装/更新的识别库。
    fn subtitle_prerequisite_packs(
        &self,
        plan: &[hearclear::subtitle_updates::Survey],
    ) -> Vec<Pack> {
        let mut packs = Vec::new();
        for pack in Pack::ALL {
            let needs_library = plan.iter().any(|item| {
                hearclear::subtitle_updates::channel_for_resource(&item.resource_id)
                    == Some(pack.channel())
                    && matches!(
                        item.status,
                        hearclear::subtitle_updates::Status::MissingAudio
                            | hearclear::subtitle_updates::Status::IncompatibleAudio { .. }
                    )
            });
            if needs_library && self.pack_update_available(pack) {
                packs.push(pack);
            }
        }
        packs
    }

    /// 字幕语言包能否勾选：现在就有可更新的字幕，或所需识别库能一起下载。
    fn subtitle_selectable(&self, plan: &[hearclear::subtitle_updates::Survey]) -> bool {
        plan.iter()
            .any(|item| item.status.available_bytes().is_some())
            || !self.subtitle_prerequisite_packs(plan).is_empty()
    }

    /// 勾选字幕语言包时，把还没装或需要更新的对应识别库也勾上，
    /// 用户不用自己去判断「字幕包要先装哪个库」。
    fn select_subtitle_prerequisites(&self) {
        if !checked(self.subtitles_update) {
            return;
        }
        let plan = self.subtitle_plan();
        for pack in self.subtitle_prerequisite_packs(&plan) {
            preferences::set_checked(self.packs[pack as usize], true);
        }
    }

    /// 字幕语言包要跳过的识别库按原因分两组：`outdated` 是识别库本身还有
    /// 新版整库可装；`mismatched` 是识别库已经是最新、字幕包还没跟上这一版。
    fn subtitle_outdated_mismatched(
        &self,
        plan: &[hearclear::subtitle_updates::Survey],
    ) -> (Vec<&'static str>, Vec<&'static str>) {
        let mut outdated = Vec::new();
        let mut mismatched = Vec::new();
        for item in plan {
            if !matches!(
                item.status,
                hearclear::subtitle_updates::Status::IncompatibleAudio { .. }
            ) {
                continue;
            }
            let label = resources::subtitle_resource_label(&item.resource_id);
            let newer_pack = hearclear::subtitle_updates::channel_for_resource(&item.resource_id)
                .and_then(|channel| Pack::ALL.into_iter().find(|pack| pack.channel() == channel))
                .is_some_and(|pack| self.pack_update_available(pack));
            if newer_pack {
                outdated.push(label);
            } else {
                mismatched.push(label);
            }
        }
        (outdated, mismatched)
    }

    /// 这个识别库当前有没有比已装内容更新的整库可下载。
    fn pack_update_available(&self, pack: Pack) -> bool {
        let installed = installed_details(&self.resource_dir, pack.channel())
            .ok()
            .flatten();
        let download = self.catalog.as_ref().and_then(|catalog| catalog.get(pack));
        download.is_some_and(|asset| !resources::install_is_current(asset, installed.as_ref()))
    }

    /// 已安装资源的简短说法：独立包写版本号，完整包写「完整包 vX」。
    fn installed_label(&self, details: &InstalledDetails) -> String {
        match details.source.as_ref() {
            Some(source) if source.kind == "bundle" => {
                format!("完整包 {}", source.tag.as_deref().unwrap_or("完整版"))
            }
            _ => details.version.to_string(),
        }
    }

    /// 下载项的简短说法：来自完整包时写完整包 tag，否则写数据库版本号。
    fn download_label(&self, download: &Download) -> String {
        match &download.source {
            Source::Bundle { tag, .. } => format!("完整包 {tag}"),
            Source::Independent => download.version.to_string(),
        }
    }

    fn refresh_download_options(&self) {
        let music_features =
            hearclear::subtitle_updates::music_features(&self.resource_dir, &self.language);
        // 复选框本身只写包名，版本与体积放在同一行右侧的状态文字里。
        for (index, (pack, button)) in Pack::ALL.into_iter().zip(self.packs).enumerate() {
            let installed = installed_details(&self.resource_dir, pack.channel())
                .ok()
                .flatten();
            let download = self.catalog.as_ref().and_then(|catalog| catalog.get(pack));
            let mut detail = String::new();
            match (installed.as_ref(), download) {
                (Some(installed), Some(download))
                    if resources::install_is_current(download, Some(installed)) =>
                {
                    detail = format!("已安装 {} · 已是最新", self.installed_label(installed));
                }
                (Some(installed), Some(download)) => {
                    detail = format!(
                        "已安装 {} · 可更新到 {}",
                        self.installed_label(installed),
                        self.download_label(download)
                    );
                    append_size(&mut detail, download.size);
                }
                (None, Some(download)) => {
                    detail = format!("未安装 · 可安装 {}", self.download_label(download));
                    append_size(&mut detail, download.size);
                }
                (Some(installed), None) => {
                    detail = format!("已安装 {}", self.installed_label(installed));
                }
                (None, None) => {
                    if self.catalog.is_some() {
                        detail = "暂无可下载版本".into();
                    }
                }
            }
            if pack == Pack::Music && installed.is_some() && !music_features.mission_lyrics {
                detail.push_str(" · 不含剧情歌曲");
            }
            if let Some(date) = download.and_then(|item| item.published.as_deref()) {
                detail.push_str(" · 上传 ");
                detail.push_str(date);
            }
            set_text(button, pack.label());
            set_text(self.pack_status[index], &detail);
        }
        let upgrade_asset = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.upgrade.as_ref());
        let police_installed = installed_version(&self.resource_dir, Channel::Police)
            .ok()
            .flatten();
        let mut upgrade_detail = String::new();
        match (self.catalog.as_ref(), upgrade_asset) {
            (None, _) => {}
            (Some(_), None) => upgrade_detail.push_str("暂无可用的更新"),
            (Some(_), Some(upgrade)) => {
                let mut parts = Vec::new();
                if let Some(size) = upgrade.size {
                    parts.push(resources::size_text(size));
                }
                parts.push(match self.upgrade_state() {
                    resources::UpgradeState::Applied(version) => {
                        format!("已应用 · 警频播报 {version}")
                    }
                    resources::UpgradeState::Available => match police_installed {
                        Some(version) => format!("可安装 · 当前警频播报 {version}"),
                        None => "需先安装或同时勾选警频播报".into(),
                    },
                });
                if let Some(date) = upgrade.published.as_deref() {
                    parts.push(format!("上传 {date}"));
                }
                upgrade_detail = parts.join(" · ");
            }
        }
        set_text(self.upgrade, "警频播报增量补丁");
        set_text(self.upgrade_status, &upgrade_detail);
        let plan = self.subtitle_plan();
        let available = plan
            .iter()
            .filter_map(|item| item.status.available_bytes())
            .collect::<Vec<_>>();
        // 音频修订对不上有两种原因：识别库本身太旧（还有新版整库可装），
        // 或识别库已经是最新、只是字幕包还绑在别的音频修订上。分开说，
        // 免得用户明明装好了最新整库，还被告知「需先更新识别库」。
        let (outdated, _mismatched) = self.subtitle_outdated_mismatched(&plan);
        // 识别库没装或需要更新时会随字幕一起勾上，所以状态里只报「识别库将一并更新」；
        // 识别库已是最新、字幕包暂时没有对应版本的情况不展示。
        let needed_packs = self.subtitle_prerequisite_packs(&plan);
        let needs_library: Vec<&str> = Pack::ALL
            .into_iter()
            .filter(|pack| needed_packs.contains(pack))
            .map(Pack::label)
            .collect();
        let current = plan
            .iter()
            .filter(|item| {
                matches!(
                    item.status,
                    hearclear::subtitle_updates::Status::Current { .. }
                )
            })
            .count();
        let missing = plan
            .iter()
            .filter(|item| {
                matches!(
                    item.status,
                    hearclear::subtitle_updates::Status::MissingAudio
                )
            })
            .count();
        let selectable = self.subtitle_selectable(&plan);
        let mut subtitle_detail = String::new();
        if self.catalog_lookup.is_some() {
            subtitle_detail.push_str("正在检查…");
        } else if self.subtitle_error.is_some() {
            subtitle_detail.push_str("暂时查不到字幕更新，请稍后点「检查更新」重试");
        } else if self.subtitle_catalog.is_some() {
            subtitle_detail =
                resources::subtitle_status_text(&available, &needs_library, current, missing);
            if let Some(date) = self
                .subtitle_catalog
                .as_ref()
                .and_then(|catalog| catalog.published.as_deref())
            {
                subtitle_detail.push_str(" · 上传 ");
                subtitle_detail.push_str(date);
            }
            let channels = resources::subtitle_channel_text(&plan, &outdated);
            if !channels.is_empty() {
                subtitle_detail.push_str("\r\n");
                subtitle_detail.push_str(&channels);
            }
        }
        set_text(
            self.subtitles_update,
            &format!("更新字幕语言包（{}）", language_label(&self.language)),
        );
        set_text(self.subtitle_status, &subtitle_detail);
        if !selectable
            && self.catalog_lookup.is_none()
            && self.job.is_none()
            && checked(self.subtitles_update)
        {
            preferences::set_checked(self.subtitles_update, false);
        }
        self.refresh_download_selection_with_plan(&plan);
    }

    /// 增量包相对当前警频库走到哪一步：靠 `.applied` 标记 + 已装版本判断，
    /// 两者一致才算"已应用"（整库被换回旧版就自动回到"可安装"）。
    fn upgrade_state(&self) -> resources::UpgradeState {
        let applied = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.upgrade.as_ref())
            .and_then(|upgrade| resources::upgrade_applied(&self.download_dir, &upgrade.filename));
        let installed = installed_version(&self.resource_dir, Channel::Police)
            .ok()
            .flatten();
        resources::upgrade_state(installed, applied)
    }

    fn refresh_download_selection(&self) {
        let plan = self.subtitle_plan();
        self.refresh_download_selection_with_plan(&plan);
    }

    fn refresh_download_selection_with_plan(&self, plan: &[hearclear::subtitle_updates::Survey]) {
        let checking = self.catalog_lookup.is_some();
        let busy = self.job.is_some();
        // 「已是最新」的库没有可下载的东西：勾上只会空跑一遍校验，所以直接取消
        // 勾选并停用。目录还没查到时不动用户的勾选（checking 或 catalog 为空）。
        let settle = !busy && !checking && self.catalog.is_some();
        let mut selected = 0;
        let mut unavailable = 0;
        let mut bytes = 0u64;
        let mut known_size = true;
        for (pack, button) in Pack::ALL.into_iter().zip(self.packs) {
            let installed = installed_details(&self.resource_dir, pack.channel())
                .ok()
                .flatten();
            let download = self.catalog.as_ref().and_then(|catalog| catalog.get(pack));
            let available = download
                .is_some_and(|asset| !resources::install_is_current(asset, installed.as_ref()));
            let mut chosen = checked(button);
            if settle && chosen && !available {
                preferences::set_checked(button, false);
                chosen = false;
            }
            if chosen {
                selected += 1;
                match download.and_then(|asset| asset.size) {
                    Some(size) => bytes += size,
                    None => known_size = false,
                }
            }
            unavailable += usize::from(chosen && !available);
            // Allow users to clear a selection even if the refreshed catalog omits that pack.
            let selectable = !busy && (checking || self.catalog.is_none() || available || chosen);
            unsafe { EnableWindow(button, i32::from(selectable)) };
        }
        // 已经应用过的增量包不给再勾（点了也只是白跑一遍下载校验）。
        let upgrade_done = matches!(self.upgrade_state(), resources::UpgradeState::Applied(_));
        let upgrade_asset = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.upgrade.as_ref());
        let upgrade_available = upgrade_asset.is_some() && !upgrade_done;
        let mut chosen_upgrade = checked(self.upgrade);
        if settle && chosen_upgrade && !upgrade_available {
            preferences::set_checked(self.upgrade, false);
            chosen_upgrade = false;
        }
        if chosen_upgrade {
            selected += 1;
            match upgrade_asset.and_then(|asset| asset.size) {
                Some(size) => bytes += size,
                None => known_size = false,
            }
        }
        unavailable += usize::from(chosen_upgrade && !upgrade_available);
        let selectable_upgrade = !upgrade_done
            && !busy
            && (checking || self.catalog.is_none() || upgrade_available || chosen_upgrade);
        unsafe { EnableWindow(self.upgrade, i32::from(selectable_upgrade)) };
        let subtitle_bytes = plan
            .iter()
            .filter_map(|item| item.status.available_bytes())
            .reduce(|total, bytes| total + bytes);
        let subtitles_selectable = self.subtitle_selectable(plan);
        let mut chosen_subtitles = checked(self.subtitles_update);
        if settle && chosen_subtitles && !subtitles_selectable {
            preferences::set_checked(self.subtitles_update, false);
            chosen_subtitles = false;
        }
        if chosen_subtitles {
            selected += 1;
            // 需要先装/更新识别库时字幕本身还没有体积，识别库那几行的体积由上面累加。
            if let Some(size) = subtitle_bytes {
                bytes += size;
            }
        }
        unavailable += usize::from(chosen_subtitles && !subtitles_selectable);
        let selectable_subtitles = !busy && (checking || subtitles_selectable || chosen_subtitles);
        unsafe { EnableWindow(self.subtitles_update, i32::from(selectable_subtitles)) };
        let hint = if busy {
            "正在处理所选资源，完成后这里会显示结果。".to_owned()
        } else if checking {
            format!("已选 {selected} 项，正在检查更新，检查完成后即可下载。")
        } else if self.catalog.is_none() {
            "还没查到可用版本，请点「检查更新」。".into()
        } else if selected == 0 {
            "勾选要安装或更新的资源，再点「下载并安装所选」。".into()
        } else if unavailable != 0 {
            format!(
                "已选 {selected} 项，其中 {unavailable} 项暂不可下载，请取消该项或重新检查更新。"
            )
        } else if known_size && bytes > 0 {
            format!("已选 {selected} 项 · 约 {}", resources::size_text(bytes))
        } else {
            format!("已选 {selected} 项")
        };
        set_text(self.download_selection, &hint);
        unsafe {
            EnableWindow(
                self.download,
                i32::from(!busy && !checking && selected > 0 && unavailable == 0),
            );
            EnableWindow(self.refresh_releases, i32::from(!busy && !checking));
        }
    }

    fn refresh_channels(&mut self) {
        self.next_status = Instant::now() + Duration::from_millis(650);
        let live = Report::running(&self.directory);
        let resources = live
            .as_ref()
            .filter(|report| report.matches_resources(&self.resource_dir, &self.language));
        for (index, channel) in Channel::ALL.into_iter().enumerate() {
            let status = resources.map_or_else(
                || ChannelStatus::inspect(&self.resource_dir, channel),
                |report| report.channels[index],
            );
            if self.channel_labels[index] != Some(status) {
                set_text(self.channel_status[index], status.label());
                self.channel_labels[index] = Some(status);
            }
            let display = live.as_ref().map_or("游戏未运行", |report| {
                report.hud.map_or("状态未上报", |hud| {
                    hud.label(channel, report.channels[index])
                })
            });
            if self.channel_live_labels[index] != display {
                set_text(self.channel_live[index], display);
                self.channel_live_labels[index] = display;
            }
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
                    .map(|(index, detail)| format!("{}：{detail}", CHANNEL_NAMES[index]))
                    .or_else(|| {
                        report
                            .loaded
                            .iter()
                            .enumerate()
                            .find_map(|(index, loaded)| {
                                let loaded = loaded.parse::<DatabaseVersion>().ok()?;
                                let installed =
                                    installed_version(&self.resource_dir, Channel::ALL[index])
                                        .ok()
                                        .flatten()?;
                                (installed > loaded).then(|| {
                                    format!(
                                        "{}有新版本。在游戏里关掉再打开该频道后加载。",
                                        CHANNEL_NAMES[index]
                                    )
                                })
                            })
                    })
                    .or_else(|| {
                        report
                            .channels
                            .iter()
                            .enumerate()
                            .find_map(|(index, status)| {
                                (*status == ChannelStatus::Missing
                                    && installed_version(&self.resource_dir, Channel::ALL[index])
                                        .ok()
                                        .flatten()
                                        .is_some())
                                .then(|| {
                                    format!(
                                        "{}已安装。在游戏里关掉再打开该频道后加载。",
                                        CHANNEL_NAMES[index]
                                    )
                                })
                            })
                    })
            })
            .or_else(|| {
                // 游戏在跑，但用的不是这里设的资源目录：把实际目录说出来，
                // 否则「为什么没加载」在界面上完全看不出来。
                live.as_ref()
                    .filter(|report| !report.matches_resources(&self.resource_dir, &self.language))
                    .map(|report| {
                        format!(
                            "游戏正在用另一个资源目录：{}。这里设置的是：{}",
                            report.resource_root().display(),
                            self.resource_dir.display()
                        )
                    })
            })
            .unwrap_or_else(|| CHANNEL_HINT.to_string());
        if self.channel_note != note {
            set_text(self.channel_labels_and_hint[0], &note);
            self.channel_note = note;
        }
    }

    /// 保存所有页面的设置；失败时把原因显示在状态行并返回 `false`。
    fn save(&mut self) -> bool {
        let [radio, music, npc, police] = self.channel_checks.map(checked);
        let channels = Channels {
            radio,
            music,
            npc,
            police,
        };
        let styles = self.styles.values().and_then(|mut styles| {
            self.police.apply(&mut styles)?;
            self.appearance.apply(&mut styles)?;
            self.preview.apply_layout(&mut styles);
            let mut channel_hotkeys = [None; Channel::ALL.len()];
            for (i, control) in self.channel_hotkeys.into_iter().enumerate() {
                channel_hotkeys[i] = preferences::read_hotkey(control, CHANNEL_NAMES[i])?;
            }
            let npc_mode = if preferences::current(self.npc_mode) == 1 {
                NpcMode::Precision
            } else {
                NpcMode::Completion
            };
            self.preferences.apply(
                &self.directory,
                channels,
                channel_hotkeys,
                checked(self.steady_lyrics),
                checked(self.media_stereo_filter),
                npc_mode,
                checked(self.npc_completion_startup),
                styles,
            )
        });
        match styles {
            Ok(settings) => {
                self.preferences.remember_npc_mode(settings.npc_mode);
                self.preferences
                    .remember_npc_completion_startup(settings.npc_completion_startup);
                self.styles.remember_saved_values(&settings.subtitle_styles);
                self.police.fill_defaults(&settings.subtitle_styles);
                self.resource_dir = settings.resource_root(&self.directory);
                self.language.clone_from(&settings.language);
                let layout = settings
                    .use_custom_layout
                    .then(|| settings.load_hud_layout(&self.directory).ok().flatten())
                    .flatten();
                self.appearance.fill(&settings, layout.as_ref());
                if self.page == Page::Channels {
                    self.refresh_channels();
                }
                set_text(
                    self.resource_label,
                    &format!("资源目录：{}", self.resource_dir.display()),
                );
                set_text(
                    self.preferences_status,
                    "已保存。更换目录或数据库语言后重启游戏。",
                );
                true
            }
            Err(error) => {
                set_text(self.preferences_status, &format!("保存失败：{error}"));
                false
            }
        }
    }

    fn start(&mut self) {
        if self.job.is_some() || self.catalog_lookup.is_some() {
            return;
        }
        let Some(catalog) = &self.catalog else {
            self.check_catalog();
            return;
        };
        let selected: Option<Vec<_>> = Pack::ALL
            .into_iter()
            .zip(self.packs)
            .filter(|&(_, button)| checked(button))
            .map(|(pack, _)| catalog.get(pack).cloned().map(|item| (pack, item)))
            .collect();
        let Some(mut selected) = selected else {
            self.refresh_download_selection();
            return;
        };
        // 没勾就不许装：这里要是无条件取 catalogue 的 upgrade，
        // 每个用户点「下载并安装所选」都会顺带装一遍增量包。
        let upgrade = if checked(self.upgrade) {
            catalog.upgrade.clone()
        } else {
            None
        };
        // 只有真的拿到增量包才算「要装增量包」：勾着但上游没提供时，
        // 不该把它写进确认清单，也不该用「先装警频播报」挡住其它选择。
        let wants_upgrade = upgrade.is_some();
        if wants_upgrade {
            // 增量包只改警频那几个文件，底库必须是它认得的那一版，否则装了也白装。
            let police_installed = installed_version(&self.resource_dir, Channel::Police)
                .ok()
                .flatten()
                .is_some();
            let police_selected = selected.iter().any(|(pack, _)| *pack == Pack::Police);
            if !police_installed && !police_selected {
                let police = Pack::Police.label();
                set_text(
                    self.status,
                    &format!(
                        "警频播报增量补丁只升级警频识别库：请把「{police}」完整库一起勾上，再装补丁。"
                    ),
                );
                return;
            }
        }
        let wants_subtitles = checked(self.subtitles_update);
        let mut auto_checked: Vec<Pack> = Vec::new();
        let mut subtitle_surveys: Vec<hearclear::subtitle_updates::Survey> = Vec::new();
        let subtitle_index = if wants_subtitles {
            let Some(index) = self.subtitle_catalog.clone() else {
                set_text(
                    self.status,
                    "字幕语言包索引还没查到，请先点「检查更新」；已安装的识别库本身仍可正常使用。",
                );
                return;
            };
            let surveys = self.subtitle_plan();
            let has_subtitles = surveys
                .iter()
                .any(|item| item.status.available_bytes().is_some());
            let prerequisites = self.subtitle_prerequisite_packs(&surveys);
            subtitle_surveys = surveys;
            if !has_subtitles && prerequisites.is_empty() {
                set_text(self.status, "字幕语言包已是最新，没有需要安装的内容。");
                return;
            }
            // 字幕语言包需要先装或更新对应识别库时，自动把那些识别库加进本批安装，
            // 用户在确认框里能直接看到它们和体积。
            for pack in prerequisites {
                if !selected.iter().any(|(chosen, _)| *chosen == pack) {
                    if let Some(asset) = catalog.get(pack).cloned() {
                        selected.push((pack, asset));
                        preferences::set_checked(self.packs[pack as usize], true);
                        auto_checked.push(pack);
                    }
                }
            }
            Some(index)
        } else {
            None
        };
        if selected.is_empty() && !wants_upgrade && !wants_subtitles {
            set_text(self.status, "请至少选择一个资源库。");
            return;
        }
        // 装资源会覆盖同名目录，先问一句，别把正在用的库换掉。把实际的安装顺序
        // 写成编号清单：整库 → 增量包 → 字幕语言包，和后台线程执行的次序一致。
        let mut plan: Vec<String> = Vec::new();
        for (pack, asset) in &selected {
            let mut line = format!(
                "{}. {} {}",
                plan.len() + 1,
                pack.label(),
                self.download_label(asset)
            );
            append_size(&mut line, asset.size);
            plan.push(line);
        }
        if wants_upgrade {
            plan.push(format!(
                "{}. 警频播报增量补丁（只升级警频识别库）",
                plan.len() + 1
            ));
        }
        if wants_subtitles {
            let count = subtitle_surveys
                .iter()
                .filter(|item| item.status.available_bytes().is_some())
                .count();
            let line = if count == 0 {
                format!(
                    "{}. 字幕语言包（{}，识别库更新后自动安装）",
                    plan.len() + 1,
                    language_label(&self.language)
                )
            } else {
                format!(
                    "{}. 字幕语言包（{}，{count} 项）",
                    plan.len() + 1,
                    language_label(&self.language)
                )
            };
            plan.push(line);
        }
        let plan = plan.join("\n");
        let bundle_hint = if selected
            .iter()
            .any(|(_, asset)| matches!(asset.source, Source::Bundle { .. }))
        {
            "完整包只按需提取所选识别库，不下载程序本体。\n\n"
        } else {
            ""
        };
        if !confirm(
            self.hwnd,
            &format!(
                "将按下面的顺序安装到：\n{}\n\n{bundle_hint}{plan}\n\n这里已存在的同名资源会被覆盖，继续吗？",
                self.resource_dir.display()
            ),
        ) {
            for pack in auto_checked {
                preferences::set_checked(self.packs[pack as usize], false);
            }
            self.refresh_download_selection();
            set_text(self.status, "已取消安装。");
            return;
        }

        let (sender, updates) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let root = self.resource_dir.clone();
        let cache = self.download_dir.clone();
        let subtitle_locale = self.language.clone();
        let subtitle_outdated = if subtitle_index.is_some() {
            self.subtitle_outdated_mismatched(&subtitle_surveys).0
        } else {
            Vec::new()
        };
        // 增量包按 mods 目录定位已装的库，和整包用的是同一个根。
        let mods = self.directory.clone();
        let spawn = thread::Builder::new()
            .name("HearClear download".into())
            .spawn(move || {
                let status = |message| {
                    let _ = sender.send(Update::Status(message));
                };
                // 下载进度回主线程画进度条：字节数从哪来就报哪来，没有总量就报 0。
                let progress = |done, total| {
                    let _ = sender.send(Update::Progress(done, total));
                };
                let result = (|| {
                    let mut installed = Vec::new();
                    let mut failed = Vec::new();
                    for (pack, asset) in selected {
                        match resources::fetch(
                            pack,
                            &asset,
                            &cache,
                            &root,
                            &worker_cancel,
                            &status,
                            &progress,
                        ) {
                            Ok(message) => {
                                installed.push(message);
                                let _ = sender.send(Update::Installed(pack));
                            }
                            Err(error) if worker_cancel.load(Ordering::Relaxed) => {
                                return Err(error)
                            }
                            Err(error) => failed.push(format!("{}：{error}", pack.label())),
                        }
                    }
                    // 顺序固定：所有整包先装完，最后才动增量补丁。
                    if let Some(upgrade) = upgrade {
                        let label = "警频播报增量补丁";
                        match resources::fetch_upgrade(
                            &upgrade,
                            &cache,
                            &mods,
                            &worker_cancel,
                            &status,
                            &progress,
                        ) {
                            Ok(message) => {
                                installed.push(message);
                                let _ = sender.send(Update::Upgraded);
                            }
                            Err(error) if worker_cancel.load(Ordering::Relaxed) => {
                                return Err(error)
                            }
                            Err(error) => failed.push(format!("{label}：{error}")),
                        }
                    }
                    // 字幕语言包只写各识别库下的 languages/<locale>/ 独立文件，
                    // 不碰旧包原有字幕；校验不通过就保留旧文件并报错。
                    if let Some(index) = subtitle_index {
                        match resources::install_subtitle_updates(
                            &index,
                            &root,
                            &subtitle_locale,
                            &cache,
                            &subtitle_outdated,
                            &worker_cancel,
                            &status,
                            &progress,
                        ) {
                            Ok(messages) if !messages.is_empty() => {
                                installed.extend(messages);
                                let _ = sender.send(Update::SubtitlesDone);
                            }
                            Ok(_) => {}
                            Err(error) if worker_cancel.load(Ordering::Relaxed) => {
                                return Err(error)
                            }
                            Err(error) => failed.push(format!("字幕语言包：{error}")),
                        }
                    }
                    if failed.is_empty() {
                        return Ok(installed.join("\n"));
                    }
                    installed.extend(failed);
                    Err(installed.join("\n").into())
                })();
                let _ = sender.send(Update::Finished(result));
            });
        if let Err(error) = spawn {
            set_text(self.status, &format!("无法开始下载：{error}"));
            return;
        }
        self.job = Some(Job { updates, cancel });
        self.set_busy(true);
        // 新任务开始，先把上一条进度清掉。
        progress::clear(self.download_progress);
        set_text(self.status, "正在准备下载…");
    }

    fn poll(&mut self, owner: HWND) {
        let Some(job) = &self.job else { return };
        loop {
            let result = match job.updates.try_recv() {
                Ok(Update::Status(message)) => {
                    set_text(self.status, &message);
                    continue;
                }
                Ok(Update::Progress(done, total)) => {
                    progress::set(self.download_progress, done, total);
                    continue;
                }
                Ok(Update::Installed(pack)) => {
                    preferences::set_checked(self.packs[pack as usize], false);
                    // 装完就把这一行改成「已安装」，否则界面还停在「可安装」，
                    // 看着像没装成功，用户多半会再点一次下载。
                    self.refresh_download_options();
                    continue;
                }
                Ok(Update::Upgraded) => {
                    preferences::set_checked(self.upgrade, false);
                    // 应用成功后重画增量那一行，让「已应用（警频库 → X）」立刻出现。
                    self.refresh_download_options();
                    continue;
                }
                Ok(Update::SubtitlesDone) => {
                    preferences::set_checked(self.subtitles_update, false);
                    self.refresh_download_options();
                    continue;
                }
                Ok(Update::Finished(result)) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("下载任务意外退出。".into()),
            };
            let cancelled = job.cancel.load(Ordering::Relaxed);
            self.job = None;
            self.set_busy(false);
            // 任务结束，进度条不留着半满的样子。
            progress::clear(self.download_progress);
            if self.exit_when_idle {
                self.exit_when_idle = false;
                unsafe { DestroyWindow(owner) };
                return;
            }
            match result {
                Ok(message) => set_text(self.status, &message),
                Err(error) if cancelled => set_text(self.status, &error.to_string()),
                Err(error) => {
                    let detail = error.to_string();
                    // 弹窗关掉以后状态区还留着同一份说明，用户回头能看到哪一步失败。
                    set_text(self.status, &format!("下载或安装失败：\n{detail}"));
                    message_box(owner, &detail);
                }
            }
            return;
        }
    }

    fn set_busy(&self, busy: bool) {
        for button in [
            self.about_tab,
            self.subtitles_tab,
            self.styles_tab,
            self.appearance_tab,
            self.police_tab,
            self.position_tab,
            self.channels_tab,
            self.downloads_tab,
        ] {
            unsafe { EnableWindow(button, i32::from(!busy)) };
        }
        self.refresh_download_options();
        set_text(self.close, if busy { "取消" } else { "关闭" });
    }

    fn open_resources(&self) {
        // 目录可能还不存在，先建出来再让资源管理器打开。
        let _ = std::fs::create_dir_all(&self.resource_dir);
        let path = wide(&self.resource_dir.display().to_string());
        unsafe {
            let _ = ShellExecuteW(
                self.hwnd,
                wide("explore").as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn close(&mut self, hwnd: HWND) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
            // 更新已经备好时，下载一停就退出，好让替换脚本接手。
            self.exit_when_idle = true;
            set_text(self.status, "正在取消下载…");
        } else {
            unsafe { DestroyWindow(hwnd) };
        }
    }
}

pub(super) fn control(
    parent: HWND,
    module: HINSTANCE,
    class: *const u16,
    style: u32,
    bounds: [i32; 4],
    id: usize,
    text: &str,
) -> Result<HWND> {
    // 坐标一律按 96 DPI 的设计稿写，这里统一换算成屏幕像素。
    let [x, y, width, height] = ui::scale_bounds(bounds);
    let caption = wide(text);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class,
            caption.as_ptr(),
            WS_VISIBLE | WS_CHILD | style,
            x,
            y,
            width,
            height,
            parent,
            id as isize,
            module,
            null(),
        )
    };
    if hwnd == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ui::remember(hwnd, bounds);
    ui::apply_font(hwnd);
    Ok(hwnd)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return 0;
    }
    // 自绘下拉列表的行高：设计稿 24 px，跟着 DPI 放大。控件创建时父窗口
    // 还没挂上状态，所以要在取 GWLP_USERDATA 之前处理。
    if message == WM_MEASUREITEM {
        if let Some(item) = unsafe { (lparam as *mut MEASUREITEMSTRUCT).as_mut() } {
            if item.CtlType == ODT_COMBOBOX {
                item.itemHeight = ui::scale(24) as u32;
                return 1;
            }
        }
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_DRAWITEM {
        let handled = unsafe {
            (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<SetupWindow>).as_ref()
        }
        .and_then(|state| state.try_borrow().ok())
        .is_some_and(|state| state.draw_item(lparam));
        if handled {
            return 1;
        }
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // 底色与文字色：标签、分组框、按钮铺同一个底色，输入框亮一档。
    if let Some(result) = theme::handle_color(message, wparam, lparam) {
        return result;
    }
    // 取色对话框是模态的，会继续泵消息给自绘色块（WM_DRAWITEM）。这里只拿
    // 不可变借用：外层若拿着可变借用，模态期间色块就画不出来。
    if message == WM_COMMAND {
        let control_id = wparam & 0xffff;
        let notification = (wparam >> 16) as u32;
        if notification == BN_CLICKED
            && (preferences::FIRST_COLOR_PICKER..=preferences::LAST_COLOR_PICKER)
                .contains(&control_id)
        {
            let state = unsafe {
                (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<SetupWindow>).as_ref()
            };
            if let Some(state) = state.and_then(|state| state.try_borrow().ok()) {
                state.appearance.choose_color(hwnd, control_id);
            }
            return 0;
        }
    }
    if matches!(
        message,
        WM_COMMAND | WM_TIMER | WM_CLOSE | WM_SIZE | WM_GETMINMAXINFO | WM_DPICHANGED
    ) {
        let state = unsafe {
            (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<SetupWindow>).as_ref()
        };
        if let Some(mut state) = state.and_then(|state| state.try_borrow_mut().ok()) {
            match message {
                WM_COMMAND => {
                    let control_id = wparam & 0xffff;
                    let notification = (wparam >> 16) as u32;
                    match (control_id, notification) {
                        (SUBTITLES_TAB, BN_CLICKED) => state.show_page(Page::Preferences),
                        (STYLES_TAB, BN_CLICKED) => state.show_page(Page::Styles),
                        (APPEARANCE_TAB, BN_CLICKED) => state.show_page(Page::Appearance),
                        (POLICE_TAB, BN_CLICKED) => state.show_page(Page::Police),
                        (POSITION_TAB, BN_CLICKED) => state.show_page(Page::Position),
                        (RESET_POSITIONS, BN_CLICKED) => state.preview.reset(),
                        (CHANNELS_TAB, BN_CLICKED) => state.show_page(Page::Channels),
                        (DOWNLOADS_TAB, BN_CLICKED) => state.show_page(Page::Downloads),
                        (ABOUT_TAB, BN_CLICKED) => state.show_page(Page::About),
                        (ABOUT_CHECK, BN_CLICKED) => state.check_app_update(),
                        (preferences::SAVE, BN_CLICKED) => {
                            state.save();
                        }
                        (preferences::USE_LAYOUT, BN_CLICKED) => {
                            state.preferences.refresh_layout(&state.directory)
                        }
                        (preferences::BROWSE_LAYOUT, BN_CLICKED) => {
                            if let Err(error) =
                                state.preferences.browse_layout(hwnd, &state.directory)
                            {
                                set_text(
                                    state.preferences_status,
                                    &format!("无法选用布局：{error}"),
                                );
                            }
                        }
                        (preferences::BROWSE_RESOURCES, BN_CLICKED) => {
                            if let Err(error) =
                                state.preferences.browse_resources(hwnd, &state.directory)
                            {
                                set_text(state.preferences_status, &error.to_string());
                            }
                        }
                        (DOWNLOAD, BN_CLICKED) => state.start(),
                        (REFRESH_RELEASES, BN_CLICKED) => state.check_catalog(),
                        (OPEN_RESOURCES, BN_CLICKED) => state.open_resources(),
                        // 四个整库、增量包和字幕语言包都要跟着刷新一次：它们共用
                        // 「已选 N 项」和下载按钮的启用状态。
                        (_, BN_CLICKED)
                            if state.packs.contains(&lparam)
                                || lparam == state.upgrade
                                || lparam == state.subtitles_update =>
                        {
                            if lparam == state.subtitles_update {
                                state.select_subtitle_prerequisites();
                            }
                            state.refresh_download_selection();
                        }
                        (CLOSE, BN_CLICKED) => state.close(hwnd),
                        (NPC_MODE_COMBO, CBN_SELCHANGE) => state.sync_npc_completion_startup(),
                        (preferences::POLICE_CARD_STYLE_COMBO, CBN_SELCHANGE) => {
                            state.police.sync_style();
                        }
                        (
                            id @ preferences::FIRST_FONT_COMBO..=preferences::LAST_FONT_COMBO,
                            CBN_SELCHANGE,
                        )
                        | (
                            id @ preferences::FIRST_FONT_COMBO..=preferences::LAST_FONT_COMBO,
                            CBN_SETFOCUS,
                        ) => state.styles.focus_font(id),
                        (_, EN_CHANGE) if state.appearance.input_changed(lparam) => {}
                        (_, EN_CHANGE) if state.preferences.layout_input_changed(lparam) => {
                            state.preferences.refresh_layout(&state.directory);
                        }
                        _ => {}
                    }
                }
                WM_TIMER => {
                    state.poll(hwnd);
                    state.poll_catalog();
                    state.poll_app_update();
                    if state.page == Page::Channels && Instant::now() >= state.next_status {
                        state.refresh_channels();
                    }
                }
                WM_CLOSE => state.close(hwnd),
                WM_DPICHANGED => {
                    // 屏幕缩放变了：换字体、按新密度重排，再把窗口挪到系统建议的位置。
                    let new_dpi = (wparam & 0xffff) as i32;
                    ui::set_dpi(new_dpi);
                    ui::apply_font_to_children(hwnd);
                    ui::apply_layout(hwnd);
                    if let Some(rect) = unsafe { (lparam as *mut RECT).as_mut() } {
                        unsafe {
                            SetWindowPos(
                                hwnd,
                                0,
                                rect.left,
                                rect.top,
                                rect.right - rect.left,
                                rect.bottom - rect.top,
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            )
                        };
                    }
                    state.layout_position_page(state.page == Page::Position);
                    state.preview.repaint();
                    state.styles.repaint();
                    state.appearance.repaint();
                }
                WM_SIZE if state.page == Page::Position && wparam != SIZE_MINIMIZED as usize => {
                    state.layout_position_page(true);
                }
                WM_GETMINMAXINFO if state.page == Page::Position => {
                    if let Some(info) = unsafe { (lparam as *mut MINMAXINFO).as_mut() } {
                        info.ptMinTrackSize.x = COMPACT_WINDOW[0];
                        info.ptMinTrackSize.y = 520;
                    }
                }
                _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
            }
            return 0;
        }
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) == CHECKED as isize }
}

/// 体积写法：整库是 GB 级，字幕语言包是 MB/KB 级，统一走 resources::size_text。
fn append_size(label: &mut String, size: Option<u64>) {
    if let Some(size) = size {
        label.push_str(" · ");
        label.push_str(&resources::size_text(size));
    }
}

/// 数据库语言代码在界面上的写法，和「字幕语言包（…）」那一行保持一致。
fn language_label(locale: &str) -> &'static str {
    if locale == "zh-Hant" {
        "繁體中文"
    } else {
        "简体中文"
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn set_text(hwnd: HWND, text: &str) {
    unsafe { SetWindowTextW(hwnd, wide(text).as_ptr()) };
}

fn message_box(owner: HWND, text: &str) {
    unsafe { MessageBoxW(owner, wide(text).as_ptr(), TITLE, MB_OK | MB_ICONERROR) };
}

/// 询问框：用户点「是」才继续。
fn confirm(owner: HWND, text: &str) -> bool {
    unsafe {
        MessageBoxW(
            owner,
            wide(text).as_ptr(),
            TITLE,
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub fn show_error(error: &str) {
    message_box(0, error);
}

/// 程序所在目录。
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_path_buf()))
}

/// 起替换脚本并提示用户关窗口。
fn launch_replace(dir: &Path, hwnd: HWND, status: HWND, note: &str) {
    // 替换脚本没有控制台窗口：它等本进程退出后再覆盖文件并重启程序。
    //
    // 这里不能写成 `cmd /C start "" apply-hearclear-update.cmd`：`start` 会另开
    // 一个控制台，脚本跑多久那个黑窗口就开多久，用户看着像程序崩了。直接让
    // cmd 执行脚本，配 `CREATE_NO_WINDOW`，就一个控制台都不出现。
    let mut command = Command::new("cmd");
    command
        .current_dir(dir)
        .args(["/C", "apply-hearclear-update.cmd"])
        .creation_flags(CREATE_NO_WINDOW);
    let _ = command.spawn();
    set_text(status, &format!("{note}"));
    // 关掉设置窗口 → 进程退出 → 脚本接手覆盖文件并重新启动程序。
    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
}
