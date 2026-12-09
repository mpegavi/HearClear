use super::{
    preferences::{self, Preferences, StylesPage},
    release_catalog::{Catalog, LIST_FRESHNESS},
    resources::{self, Pack},
};
use hearclear::{
    database_version::installed_version,
    radio::Channel,
    runtime_status::{ChannelStatus, Report},
    Channels, Result, Settings,
};
use std::{
    cell::RefCell,
    mem::zeroed,
    path::PathBuf,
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
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{GetStockObject, COLOR_WINDOW, DEFAULT_GUI_FONT},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
    },
};

const CLASS: *const u16 = w!("HearClearSetup");
const TITLE: *const u16 = w!("HearClear 设置");
const DOWNLOAD: usize = 100;
const CLOSE: usize = 101;
const SUBTITLES_TAB: usize = 102;
const DOWNLOADS_TAB: usize = 103;
const CHANNELS_TAB: usize = 104;
const REFRESH_RELEASES: usize = 105;
const STYLES_TAB: usize = 106;
const CHECKED: usize = 1;

enum Update {
    Status(String),
    Finished(Result<String>),
}

struct Job {
    updates: mpsc::Receiver<Update>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Preferences,
    Styles,
    Channels,
    Downloads,
}

struct SetupWindow {
    directory: PathBuf,
    preferences: Preferences,
    styles: StylesPage,
    styles_tab: HWND,
    preferences_status: HWND,
    apply: HWND,
    subtitles_tab: HWND,
    downloads_tab: HWND,
    channels_tab: HWND,
    page: Page,
    channel_checks: [HWND; 4],
    channel_status: [HWND; 4],
    channel_labels: [Option<ChannelStatus>; 4],
    channel_hint: HWND,
    steady_lyrics: HWND,
    next_status: Instant,
    language: String,
    download_controls: [HWND; 9],
    download_hint: HWND,
    refresh_releases: HWND,
    catalog: Option<Catalog>,
    catalog_lookup: Option<mpsc::Receiver<Catalog>>,
    catalog_checked: Option<Instant>,
    resource_label: HWND,
    resource_dir: PathBuf,
    download_dir: PathBuf,
    packs: [HWND; 4],
    status: HWND,
    download: HWND,
    close: HWND,
    job: Option<Job>,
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
    let exe = std::env::current_exe()?;
    let directory = exe
        .parent()
        .ok_or("GameSub executable directory unavailable")?;
    let settings = Settings::read(&directory.join("hearclear.json"))?;
    let module = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: module,
        hbrBackground: (COLOR_WINDOW + 1) as isize,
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
            580,
            580,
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
            _ => unsafe {
                if IsDialogMessageW(hwnd, &message) == 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            },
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
        let subtitles_tab = tab([20, 17, 125, 29], SUBTITLES_TAB, "字幕设置")?;
        let styles_tab = tab([152, 17, 125, 29], STYLES_TAB, "样式与同步")?;
        let channels_tab = tab([284, 17, 125, 29], CHANNELS_TAB, "频道状态")?;
        let downloads_tab = tab([416, 17, 125, 29], DOWNLOADS_TAB, "资源下载")?;
        let styles = StylesPage::create(hwnd, module, settings)?;
        let form = Preferences::create(hwnd, module, settings, &directory)?;
        let preferences_status = text(
            [20, 461, 521, 30],
            "显示设置即时生效。更换目录或数据库语言后重启游戏。",
        )?;

        let channel_hint = text(
            [20, 62, 521, 38],
            "勾选要识别的频道。保存设置后在游戏内生效。",
        )?;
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
        let mut channel_status = [0; 4];
        for (i, (channel, name)) in Channel::ALL
            .into_iter()
            .zip(["电台与播客", "音乐歌词", "NPC 对白", "警频字幕与警情卡"])
            .enumerate()
        {
            let y = 108 + 44 * i as i32;
            channel_checks[i] =
                checkbox([20, y, 204, 28], name, settings.channels.enabled(channel))?;
            channel_status[i] = text([248, y + 4, 293, 22], "")?;
        }
        let steady_lyrics = checkbox(
            [20, 314, 521, 28],
            "减少歌词动态效果（换句时直接切换）",
            settings.steady_lyrics,
        )?;

        let download_hint = text(
            [20, 62, 521, 42],
            "下载后自动安装，重启游戏后加载。警频解包需要时间，建议预留 12 GB 空间。",
        )?;
        let mut packs = [0; 4];
        for (index, pack) in Pack::ALL.into_iter().enumerate() {
            packs[index] = control(
                hwnd,
                module,
                w!("BUTTON"),
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                [20, 112 + 31 * index as i32, 521, 26],
                110 + index,
                pack.label(),
            )?;
        }
        preferences::set_checked(packs[0], true);
        let resource_dir = settings.resource_root(&directory);
        let resource_label = text(
            [20, 256, 521, 58],
            &format!("资源安装目录：{}", resource_dir.display()),
        )?;
        let status = text([20, 348, 521, 100], "")?;
        let apply = button([301, 492, 125, 30], preferences::SAVE, "保存设置")?;
        let download = button([301, 492, 125, 30], DOWNLOAD, "下载／更新所选")?;
        let refresh_releases = button([20, 492, 125, 30], REFRESH_RELEASES, "检查更新")?;
        let close = button([436, 492, 105, 30], CLOSE, "关闭")?;
        let mut state = Self {
            directory: directory.clone(),
            preferences: form,
            styles,
            styles_tab,
            preferences_status,
            apply,
            subtitles_tab,
            downloads_tab,
            channels_tab,
            page: Page::Preferences,
            channel_checks,
            channel_status,
            channel_labels: [None; 4],
            channel_hint,
            steady_lyrics,
            next_status: Instant::now(),
            language: settings.language.clone(),
            download_hint,
            refresh_releases,
            catalog: None,
            catalog_lookup: None,
            catalog_checked: None,
            download_controls: [
                download_hint,
                packs[0],
                packs[1],
                packs[2],
                packs[3],
                resource_label,
                status,
                download,
                refresh_releases,
            ],
            resource_label,
            resource_dir,
            download_dir: directory.join("HearClear-downloads"),
            packs,
            status,
            download,
            close,
            job: None,
        };
        state.show_page(Page::Preferences);
        Ok(state)
    }

    fn show_page(&mut self, page: Page) {
        if self.job.is_some() {
            return;
        }
        self.page = page;
        preferences::set_checked(self.subtitles_tab, page == Page::Preferences);
        preferences::set_checked(self.channels_tab, page == Page::Channels);
        preferences::set_checked(self.downloads_tab, page == Page::Downloads);
        self.preferences.show(page == Page::Preferences);
        preferences::set_checked(self.styles_tab, page == Page::Styles);
        self.styles.show(page == Page::Styles);
        let show =
            |hwnd, visible| unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        for hwnd in self.download_controls {
            show(hwnd, page == Page::Downloads);
        }
        for hwnd in self
            .channel_checks
            .into_iter()
            .chain(self.channel_status)
            .chain([self.channel_hint, self.steady_lyrics])
        {
            show(hwnd, page == Page::Channels);
        }
        for hwnd in [self.apply, self.preferences_status] {
            show(hwnd, page != Page::Downloads);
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

    fn check_catalog(&mut self) {
        if self.catalog_lookup.is_some() || self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        match thread::Builder::new()
            .name("HearClear database releases".into())
            .spawn(move || {
                let _ = sender.send(Catalog::check());
            }) {
            Ok(_) => {
                self.catalog_lookup = Some(receiver);
                set_text(self.download_hint, "正在检查 LocalizationPlus 数据库更新…");
                set_text(self.status, "");
                self.refresh_download_options();
            }
            Err(error) => set_text(self.status, &format!("无法检查更新：{error}")),
        }
    }

    fn poll_catalog(&mut self) {
        let Some(receiver) = &self.catalog_lookup else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(catalog) => Some(catalog),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        self.catalog_lookup = None;
        self.catalog_checked = Some(Instant::now());
        match result {
            Some(catalog) => {
                let label = if catalog.offline {
                    "备用下载版本"
                } else {
                    "上游数据库最新版本"
                };
                set_text(
                    self.download_hint,
                    &format!(
                        "{label}  {}\n安装完成后重启游戏。警频解包建议预留 12 GB。",
                        catalog.newest
                    ),
                );
                set_text(self.status, catalog.status.as_deref().unwrap_or(""));
                self.catalog = Some(catalog);
            }
            None => set_text(self.status, "版本查询意外退出，请重新检查。"),
        }
        self.refresh_download_options();
    }

    fn refresh_download_options(&self) {
        let idle = self.catalog_lookup.is_none() && self.job.is_none();
        let mut any = false;
        for (pack, button) in Pack::ALL.into_iter().zip(self.packs) {
            let current = installed_version(&self.resource_dir, pack.channel())
                .ok()
                .flatten();
            let download = self.catalog.as_ref().and_then(|catalog| catalog.get(pack));
            let mut label = pack.label().to_string();
            match (current, download) {
                (Some(current), Some(download)) if current >= download.version => {
                    label.push_str(&format!(" · 已安装 {current}"))
                }
                (Some(current), Some(download)) => label.push_str(&format!(
                    " · 已安装 {current} · 可更新到 {}",
                    download.version
                )),
                (None, Some(download)) => {
                    label.push_str(&format!(" · 可安装 {}", download.version))
                }
                (Some(current), None) => label.push_str(&format!(" · 已安装 {current}")),
                (None, None) => {
                    if self.catalog.is_some() {
                        label.push_str(" · 暂无可校验的下载");
                    }
                }
            }
            if let Some(size) = download
                .filter(|asset| current.is_none_or(|v| v < asset.version))
                .and_then(|asset| asset.size)
            {
                use std::fmt::Write;
                if size >= 1_000_000_000 {
                    let _ = write!(label, " · {:.2} GB", size as f64 / 1_000_000_000.0);
                } else {
                    let _ = write!(label, " · {:.1} MB", size as f64 / 1_000_000.0);
                }
            }
            set_text(button, &label);
            any |= download.is_some();
            unsafe { EnableWindow(button, i32::from(idle && download.is_some())) };
        }
        unsafe {
            EnableWindow(self.download, i32::from(idle && any));
            EnableWindow(self.refresh_releases, i32::from(idle));
        }
    }

    fn refresh_channels(&mut self) {
        self.next_status = Instant::now() + Duration::from_millis(650);
        let live = Report::current(&self.directory, &self.resource_dir, &self.language);
        for (index, channel) in Channel::ALL.into_iter().enumerate() {
            let status = live.as_ref().map_or_else(
                || ChannelStatus::inspect(&self.resource_dir, channel),
                |report| report.channels[index],
            );
            if self.channel_labels[index] != Some(status) {
                set_text(self.channel_status[index], status.label());
                self.channel_labels[index] = Some(status);
            }
        }
    }

    fn save(&mut self) {
        let [radio, music, npc, police] = self.channel_checks.map(checked);
        let channels = Channels {
            radio,
            music,
            npc,
            police,
        };
        let styles = self.styles.values().and_then(|styles| {
            self.preferences.apply(
                &self.directory,
                channels,
                checked(self.steady_lyrics),
                styles,
            )
        });
        match styles {
            Ok(settings) => {
                self.resource_dir = settings.resource_root(&self.directory);
                self.language = settings.language;
                if self.page == Page::Channels {
                    self.refresh_channels();
                }
                set_text(
                    self.resource_label,
                    &format!("资源安装目录：{}", self.resource_dir.display()),
                );
                set_text(
                    self.preferences_status,
                    "已保存。更换目录或数据库语言后重启游戏。",
                );
            }
            Err(error) => set_text(self.preferences_status, &format!("保存失败：{error}")),
        }
    }

    fn start(&mut self) {
        if self.job.is_some() || self.catalog_lookup.is_some() {
            return;
        }
        let Some(catalog) = self.catalog.clone() else {
            self.check_catalog();
            return;
        };
        let selected: Vec<_> = Pack::ALL.into_iter().zip(self.packs)
            .filter(|&(_, button)| unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } == CHECKED as isize)
            .filter_map(|(pack, _)| catalog.get(pack).cloned().map(|item| (pack, item)))
            .collect();
        if selected.is_empty() {
            set_text(self.status, "请至少选择一个资源库。");
            return;
        }

        let (sender, updates) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let root = self.resource_dir.clone();
        let cache = self.download_dir.clone();
        let spawn = thread::Builder::new()
            .name("HearClear download".into())
            .spawn(move || {
                let status = |message| {
                    let _ = sender.send(Update::Status(message));
                };
                let result = (|| {
                    let mut installed = Vec::new();
                    let mut failed = Vec::new();
                    for (pack, asset) in selected {
                        match resources::fetch(pack, &asset, &cache, &root, &worker_cancel, &status)
                        {
                            Ok(message) => installed.push(message),
                            Err(error) if worker_cancel.load(Ordering::Relaxed) => {
                                return Err(error)
                            }
                            Err(error) => failed.push(format!("{}：{error}", pack.label())),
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
                Ok(Update::Finished(result)) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("下载任务意外退出。".into()),
            };
            let cancelled = job.cancel.load(Ordering::Relaxed);
            self.job = None;
            self.set_busy(false);
            match result {
                Ok(message) => set_text(self.status, &message),
                Err(error) if cancelled => set_text(self.status, &error.to_string()),
                Err(error) => {
                    set_text(self.status, "下载或安装失败，可重新选择资源后重试。");
                    message_box(owner, &error.to_string());
                }
            }
            return;
        }
    }

    fn set_busy(&self, busy: bool) {
        for button in [
            self.subtitles_tab,
            self.styles_tab,
            self.channels_tab,
            self.downloads_tab,
        ] {
            unsafe { EnableWindow(button, i32::from(!busy)) };
        }
        self.refresh_download_options();
        set_text(self.close, if busy { "取消" } else { "关闭" });
    }

    fn close(&self, hwnd: HWND) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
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
    [x, y, width, height]: [i32; 4],
    id: usize,
    text: &str,
) -> Result<HWND> {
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
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    unsafe { SendMessageW(hwnd, WM_SETFONT, font as usize, 1) };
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
    if matches!(message, WM_COMMAND | WM_TIMER | WM_CLOSE) {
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
                        (CHANNELS_TAB, BN_CLICKED) => state.show_page(Page::Channels),
                        (DOWNLOADS_TAB, BN_CLICKED) => state.show_page(Page::Downloads),
                        (preferences::SAVE, BN_CLICKED) => state.save(),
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
                        (CLOSE, BN_CLICKED) => state.close(hwnd),
                        (_, EN_CHANGE) if state.preferences.layout_input_changed(lparam) => {
                            state.preferences.refresh_layout(&state.directory);
                        }
                        _ => {}
                    }
                }
                WM_TIMER => {
                    state.poll(hwnd);
                    state.poll_catalog();
                    if state.page == Page::Channels && Instant::now() >= state.next_status {
                        state.refresh_channels();
                    }
                }
                WM_CLOSE => state.close(hwnd),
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

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn set_text(hwnd: HWND, text: &str) {
    unsafe { SetWindowTextW(hwnd, wide(text).as_ptr()) };
}

fn message_box(owner: HWND, text: &str) {
    unsafe { MessageBoxW(owner, wide(text).as_ptr(), TITLE, MB_OK | MB_ICONERROR) };
}

pub fn show_error(error: &str) {
    message_box(0, error);
}
