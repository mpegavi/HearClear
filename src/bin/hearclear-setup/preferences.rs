use super::window::{control, set_text};
use hearclear::{
    hotkey::Hotkey, hud_layout::HudLayout, radio::Channel, ChannelStyle, Channels, Display,
    LyricsPosition, PoliceDisplay, Result, Settings, SubtitleStyles, MAX_SUBTITLE_OFFSET_MS,
};
use std::{
    ffi::{c_void, OsString},
    mem::{size_of, zeroed},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT},
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::{
            Controls::Dialogs::{
                CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
                OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            Input::KeyboardAndMouse::EnableWindow,
            Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS},
            WindowsAndMessaging::*,
        },
    },
};

pub(super) const SAVE: usize = 201;
pub(super) const USE_LAYOUT: usize = 202;
pub(super) const BROWSE_LAYOUT: usize = 203;
pub(super) const BROWSE_RESOURCES: usize = 204;
const CHECKED: usize = 1;

pub(super) struct Preferences {
    controls: Vec<HWND>,
    show_subtitles: HWND,
    display: HWND,
    language: HWND,
    text_size: HWND,
    bottom_margin: HWND,
    use_layout: HWND,
    layout_file: HWND,
    resource_dir: HWND,
    layout_hint: HWND,
    settings_hotkey: HWND,
    toggle_hotkey: HWND,
}

impl Preferences {
    pub fn create(
        parent: HWND,
        module: HINSTANCE,
        settings: &Settings,
        directory: &Path,
    ) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        let show_subtitles = form.checkbox(
            [20, 61, 540, 25],
            0,
            "默认显示字幕",
            settings.show_subtitles,
        )?;

        form.label([20, 98, 122, 22], "显示方式")?;
        let display = form.combo(
            [151, 94, 390, 110],
            &["中文优先", "仅显示原文", "中英双语"],
            display_index(settings.display),
        )?;
        form.label([20, 132, 122, 22], "数据库语言")?;
        let language = form.combo(
            [151, 128, 390, 100],
            &["简体中文", "繁體中文"],
            usize::from(settings.language == "zh-Hant"),
        )?;

        form.label([20, 166, 122, 22], "字幕字号")?;
        let text_size = form.edit([151, 162, 83, 24], &settings.text_size.to_string())?;
        form.label([244, 166, 300, 22], "16–72 px（以 1080p 为基准）")?;
        form.label([20, 200, 122, 22], "距画面底部")?;
        let bottom_margin = form.edit(
            [151, 196, 83, 24],
            &(settings.bottom_margin * 100.0).to_string(),
        )?;
        form.label([244, 200, 300, 22], "2–45 %")?;

        let use_layout = form.checkbox(
            [20, 235, 510, 24],
            USE_LAYOUT,
            "使用自定义 HUD 布局",
            settings.use_custom_layout,
        )?;
        let layout_text = settings
            .hud_layout_file
            .as_deref()
            .map(|path| path.to_string_lossy())
            .unwrap_or_default();
        let layout_file = form.edit([20, 264, 420, 25], &layout_text)?;
        form.button([451, 263, 90, 26], BROWSE_LAYOUT, "选择文件…")?;
        let layout_hint = form.label([20, 294, 527, 32], "")?;

        form.label([20, 330, 122, 22], "GameSub 目录")?;
        let resource_dir = form.edit(
            [151, 326, 289, 25],
            &settings.resource_dir.to_string_lossy(),
        )?;
        form.button([451, 325, 90, 26], BROWSE_RESOURCES, "浏览…")?;

        form.label([20, 368, 122, 22], "打开设置快捷键")?;
        let settings_hotkey = form.edit(
            [151, 364, 390, 25],
            &settings
                .settings_hotkey
                .map(|key| key.to_string())
                .unwrap_or_default(),
        )?;
        form.label([20, 402, 122, 22], "切换字幕快捷键")?;
        let toggle_hotkey = form.edit(
            [151, 398, 390, 25],
            &settings
                .toggle_hotkey
                .map(|key| key.to_string())
                .unwrap_or_default(),
        )?;
        form.label(
            [20, 430, 521, 25],
            "格式示例：Ctrl+Shift+U。清空某项可关闭该快捷键。",
        )?;

        let page = Self {
            controls: form.controls,
            show_subtitles,
            display,
            language,
            text_size,
            bottom_margin,
            use_layout,
            layout_file,
            resource_dir,
            layout_hint,
            settings_hotkey,
            toggle_hotkey,
        };
        page.refresh_layout(directory);
        Ok(page)
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn apply(
        &self,
        directory: &Path,
        channels: Channels,
        steady_lyrics: bool,
        subtitle_styles: SubtitleStyles,
    ) -> Result<Settings> {
        let mut settings = self.layout_settings();
        settings.show_subtitles = checked(self.show_subtitles);
        settings.channels = channels;
        settings.steady_lyrics = steady_lyrics;
        settings.subtitle_styles = subtitle_styles;
        settings.display = match current(self.display) {
            1 => Display::Source,
            2 => Display::Bilingual,
            _ => Display::Translation,
        };
        settings.language = if current(self.language) == 1 {
            "zh-Hant"
        } else {
            "zh-Hans"
        }
        .into();
        settings.text_size = entered(self.text_size)
            .trim()
            .parse()
            .map_err(|_| "字号请输入 16 到 72 之间的整数。")?;
        settings.bottom_margin = entered(self.bottom_margin)
            .trim()
            .parse::<f64>()
            .map_err(|_| "距画面底部请输入 2 到 45 之间的百分比。")?
            / 100.0;
        settings.settings_hotkey = read_hotkey(self.settings_hotkey, "打开设置快捷键")?;
        settings.toggle_hotkey = read_hotkey(self.toggle_hotkey, "切换字幕快捷键")?;
        if settings.use_custom_layout && settings.hud_layout_file.is_some() {
            settings.load_hud_layout(directory)?;
        }
        settings.save(&directory.join("hearclear.json"))?;
        self.refresh_layout(directory);
        Ok(settings)
    }

    pub fn browse_layout(&self, owner: HWND, directory: &Path) -> Result<()> {
        if let Some(path) = select_layout(owner)? {
            HudLayout::read(&path)?.ok_or("选中的 HUD 布局文件已不存在。")?;
            set_text(self.layout_file, &path.to_string_lossy());
            set_checked(self.use_layout, true);
            self.refresh_layout(directory);
        }
        Ok(())
    }

    pub fn browse_resources(&self, owner: HWND, directory: &Path) -> Result<()> {
        if let Some(path) = select_directory(owner)? {
            set_text(self.resource_dir, &path.to_string_lossy());
            self.refresh_layout(directory);
        }
        Ok(())
    }

    pub fn layout_input_changed(&self, input: HWND) -> bool {
        [self.layout_file, self.resource_dir].contains(&input)
    }

    pub fn refresh_layout(&self, directory: &Path) {
        let settings = self.layout_settings();
        let active = if settings.use_custom_layout {
            match settings.load_hud_layout(directory) {
                Ok(Some(_)) => {
                    set_text(
                        self.layout_hint,
                        "已选用 HUD 布局文件。关闭自定义布局可恢复预设字号和位置。",
                    );
                    true
                }
                Ok(None) => {
                    set_text(
                        self.layout_hint,
                        "未找到 HUD 布局文件，使用预设字号和位置。",
                    );
                    false
                }
                Err(_) => {
                    set_text(
                        self.layout_hint,
                        "布局文件无法读取。请选择有效的 HUD 布局，或关闭自定义布局。",
                    );
                    false
                }
            }
        } else {
            set_text(
                self.layout_hint,
                "使用预设字号和位置。文件留空时会查找默认的 hud-layout.json。",
            );
            false
        };
        unsafe {
            EnableWindow(self.text_size, i32::from(!active));
            EnableWindow(self.bottom_margin, i32::from(!active));
        }
    }

    fn layout_settings(&self) -> Settings {
        let layout_path = entered(self.layout_file);
        let resources = entered(self.resource_dir);
        Settings {
            resource_dir: PathBuf::from(resources.trim()),
            hud_layout_file: (!layout_path.trim().is_empty())
                .then(|| PathBuf::from(layout_path.trim())),
            use_custom_layout: checked(self.use_layout),
            ..Settings::default()
        }
    }
}

const CHANNEL_NAMES: [&str; 4] = ["电台与播客", "音乐歌词", "NPC 对白", "警频播报"];
const LYRIC_POSITIONS: [LyricsPosition; 5] = [
    LyricsPosition::FollowLayout,
    LyricsPosition::Left,
    LyricsPosition::Right,
    LyricsPosition::Top,
    LyricsPosition::Bottom,
];

pub(super) struct StylesPage {
    controls: Vec<HWND>,
    displays: [HWND; 4],
    offsets: [HWND; 4],
    lyrics_position: HWND,
    lyrics_size: HWND,
    police_display: HWND,
}

impl StylesPage {
    pub fn create(parent: HWND, module: HINSTANCE, settings: &Settings) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        let styles = settings.subtitle_styles;
        form.label([20, 64, 135, 22], "频道")?;
        form.label([166, 64, 204, 22], "字幕显示方式")?;
        form.label([393, 64, 145, 22], "时间微调（毫秒）")?;
        let mut displays = [0; 4];
        let mut offsets = [0; 4];
        for (i, channel) in Channel::ALL.into_iter().enumerate() {
            let style = styles.channel(channel);
            let y = 96 + i as i32 * 37;
            form.label([20, y + 4, 133, 24], CHANNEL_NAMES[i])?;
            displays[i] = form.combo(
                [166, y, 204, 130],
                &["跟随全局", "中文优先", "仅显示原文", "双语"],
                style.display.map_or(0, |v| display_index(v) + 1),
            )?;
            offsets[i] = form.edit([393, y, 148, 24], &style.offset_ms.to_string())?;
        }
        form.label(
            [20, 249, 521, 24],
            "正数提前，负数延后。范围 −5000 至 5000，0 为原始时间。",
        )?;

        form.label([20, 295, 133, 24], "歌词位置")?;
        let position = LYRIC_POSITIONS
            .iter()
            .position(|value| *value == styles.lyrics_position)
            .unwrap_or(0);
        let lyrics_position = form.combo(
            [166, 291, 375, 156],
            &[
                "沿用 HUD 布局",
                "左侧滚动",
                "右侧滚动",
                "顶部精简",
                "底部精简",
            ],
            position,
        )?;

        form.label([20, 333, 133, 24], "歌词字号")?;
        let lyrics_size = form.edit(
            [166, 329, 104, 24],
            &styles
                .lyrics_size
                .map_or_else(String::new, |size| size.to_string()),
        )?;
        form.label([286, 333, 255, 22], "16–72 px，留空跟随布局或全局字号")?;

        form.label([20, 371, 133, 24], "警频模式")?;
        let police_display = form.combo(
            [166, 367, 375, 110],
            &["只显示语音播报", "语音播报＋警情卡"],
            usize::from(styles.police_display == PoliceDisplay::RadioAndCard),
        )?;
        form.label(
            [20, 413, 521, 36],
            "歌词位置预设只影响歌词。警情卡的位置仍可由 HUD 布局调整。",
        )?;
        Ok(Self {
            controls: form.controls,
            displays,
            offsets,
            lyrics_position,
            lyrics_size,
            police_display,
        })
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn values(&self) -> Result<SubtitleStyles> {
        let mut channels = [ChannelStyle::default(); 4];
        for (i, style) in channels.iter_mut().enumerate() {
            style.display = match current(self.displays[i]) {
                1 => Some(Display::Translation),
                2 => Some(Display::Source),
                3 => Some(Display::Bilingual),
                _ => None,
            };
            let value = entered(self.offsets[i]);
            style.offset_ms = value
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|offset| {
                    (-MAX_SUBTITLE_OFFSET_MS..=MAX_SUBTITLE_OFFSET_MS).contains(offset)
                })
                .ok_or_else(|| {
                    format!(
                        "{}的时间微调请输入 -5000 到 5000 之间的整数。",
                        CHANNEL_NAMES[i]
                    )
                })?;
        }
        let size = entered(self.lyrics_size);
        let lyrics_size = if size.trim().is_empty() {
            None
        } else {
            Some(
                size.trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|size| (16..=72).contains(size))
                    .ok_or("歌词字号请输入 16 到 72 之间的整数。")?,
            )
        };
        let [radio, music, npc, police] = channels;
        Ok(SubtitleStyles {
            radio,
            music,
            npc,
            police,
            lyrics_size,
            lyrics_position: LYRIC_POSITIONS
                .get(current(self.lyrics_position) as usize)
                .copied()
                .unwrap_or_default(),
            police_display: if current(self.police_display) == 0 {
                PoliceDisplay::RadioOnly
            } else {
                PoliceDisplay::RadioAndCard
            },
        })
    }
}

struct Form {
    parent: HWND,
    module: HINSTANCE,
    controls: Vec<HWND>,
}

impl Form {
    fn add(
        &mut self,
        class: *const u16,
        style: u32,
        bounds: [i32; 4],
        id: usize,
        text: &str,
    ) -> Result<HWND> {
        let hwnd = control(self.parent, self.module, class, style, bounds, id, text)?;
        self.controls.push(hwnd);
        Ok(hwnd)
    }

    fn label(&mut self, bounds: [i32; 4], text: &str) -> Result<HWND> {
        self.add(w!("STATIC"), 0, bounds, 0, text)
    }

    fn button(&mut self, bounds: [i32; 4], id: usize, text: &str) -> Result<HWND> {
        self.add(w!("BUTTON"), WS_TABSTOP, bounds, id, text)
    }

    fn checkbox(&mut self, bounds: [i32; 4], id: usize, text: &str, value: bool) -> Result<HWND> {
        let control = self.add(
            w!("BUTTON"),
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            bounds,
            id,
            text,
        )?;
        set_checked(control, value);
        Ok(control)
    }

    fn edit(&mut self, bounds: [i32; 4], text: &str) -> Result<HWND> {
        self.add(
            w!("EDIT"),
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            bounds,
            0,
            text,
        )
    }

    fn combo(&mut self, bounds: [i32; 4], options: &[&str], selected: usize) -> Result<HWND> {
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            bounds,
            0,
            "",
        )?;
        for option in options {
            let text: Vec<_> = option.encode_utf16().chain(Some(0)).collect();
            if unsafe { SendMessageW(control, CB_ADDSTRING, 0, text.as_ptr() as isize) } < 0 {
                return Err("无法填充设置选项。".into());
            }
        }
        unsafe { SendMessageW(control, CB_SETCURSEL, selected, 0) };
        Ok(control)
    }
}

fn display_index(display: Display) -> usize {
    match display {
        Display::Translation => 0,
        Display::Source => 1,
        Display::Bilingual => 2,
    }
}

fn current(control: HWND) -> LRESULT {
    unsafe { SendMessageW(control, CB_GETCURSEL, 0, 0) }
}

fn checked(control: HWND) -> bool {
    unsafe { SendMessageW(control, BM_GETCHECK, 0, 0) == CHECKED as isize }
}

pub(super) fn set_checked(control: HWND, value: bool) {
    unsafe { SendMessageW(control, BM_SETCHECK, usize::from(value), 0) };
}

fn read_hotkey(control: HWND, label: &str) -> Result<Option<Hotkey>> {
    let input = entered(control);
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    input
        .parse()
        .map(Some)
        .map_err(|error| format!("{label}：{error}").into())
}

fn entered(control: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(control) }.max(0) as usize;
    let mut buffer = vec![0; length + 1];
    let written = unsafe { GetWindowTextW(control, buffer.as_mut_ptr(), buffer.len() as i32) }
        .max(0) as usize;
    String::from_utf16_lossy(&buffer[..written])
}

fn select_layout(owner: HWND) -> Result<Option<PathBuf>> {
    let mut file = [0u16; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!("HUD 布局 (*.json)\0*.json\0"),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: w!("选择 hud-layout.json"),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..unsafe { zeroed() }
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } != 0 {
        return Ok(Some(path_from_buffer(&file)));
    }
    let error = unsafe { CommDlgExtendedError() };
    if error == 0 {
        Ok(None)
    } else {
        Err(format!("无法打开文件选择窗口（{error:#x}）。").into())
    }
}

// This binding version omits the common shell PIDL type. These APIs pass
// that ID list as an opaque pointer, owned by the caller after selection.
#[repr(C)]
struct BrowseInfo {
    owner: HWND,
    root: *const c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: Option<unsafe extern "system" fn(HWND, u32, LPARAM, LPARAM) -> i32>,
    parameter: LPARAM,
    image: i32,
}

#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(info: *const BrowseInfo) -> *mut c_void;
    fn SHGetPathFromIDListEx(
        id_list: *const c_void,
        path: *mut u16,
        capacity: u32,
        flags: u32,
    ) -> BOOL;
}

fn select_directory(owner: HWND) -> Result<Option<PathBuf>> {
    let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if com < 0 {
        return Err(format!("无法初始化目录选择窗口（{com:#x}）。").into());
    }
    let mut name = [0u16; 260];
    let dialog = BrowseInfo {
        owner,
        display_name: name.as_mut_ptr(),
        title: w!("选择存放字幕资源的 GameSub 文件夹"),
        flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..unsafe { zeroed() }
    };
    let selection = unsafe { SHBrowseForFolderW(&dialog) };
    let mut file = [0u16; 32_768];
    let result = if selection.is_null() {
        Ok(None)
    } else {
        let valid =
            unsafe { SHGetPathFromIDListEx(selection, file.as_mut_ptr(), file.len() as u32, 0) };
        unsafe { CoTaskMemFree(selection.cast()) };
        if valid != 0 {
            Ok(Some(path_from_buffer(&file)))
        } else {
            Err("无法获取所选目录的本地路径。".into())
        }
    };
    unsafe { CoUninitialize() };
    result
}

fn path_from_buffer(buffer: &[u16]) -> PathBuf {
    let end = buffer
        .iter()
        .position(|&word| word == 0)
        .unwrap_or(buffer.len());
    PathBuf::from(OsString::from_wide(&buffer[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    #[test]
    fn native_controls_save_user_preferences() -> Result<()> {
        let directory =
            std::env::temp_dir().join(format!("gamesub-form-test-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        let parent = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!("GameSub form test"),
                WS_OVERLAPPED,
                0,
                0,
                580,
                580,
                0,
                0,
                module,
                std::ptr::null(),
            )
        };
        let result = (|| {
            if parent == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let form = Preferences::create(parent, module, &Settings::default(), &directory)?;
            set_checked(form.show_subtitles, false);
            set_checked(form.use_layout, false);
            unsafe {
                SendMessageW(form.display, CB_SETCURSEL, 2, 0);
                SendMessageW(form.language, CB_SETCURSEL, 1, 0);
            }
            set_text(form.text_size, "36");
            set_text(form.bottom_margin, "12.5");
            set_text(form.resource_dir, "字幕库");
            set_text(form.settings_hotkey, "");
            set_text(form.toggle_hotkey, "shift + ctrl + f23");
            let saved = form.apply(
                &directory,
                Channels::default(),
                false,
                SubtitleStyles::default(),
            )?;
            assert_eq!(saved, Settings::read(&directory.join("hearclear.json"))?);
            assert_eq!(saved.display, Display::Bilingual);
            assert_eq!(saved.language, "zh-Hant");
            assert_eq!(saved.text_size, 36);
            assert_eq!(saved.bottom_margin, 0.125);
            assert_eq!(saved.resource_root(&directory), directory.join("字幕库"));
            assert!(!saved.show_subtitles && !saved.use_custom_layout);
            assert_eq!(saved.settings_hotkey, None);
            assert_eq!(saved.toggle_hotkey, Some("Ctrl+Shift+F23".parse()?));

            set_text(form.settings_hotkey, "Ctrl+Shift+F23");
            assert!(form
                .apply(
                    &directory,
                    Channels::default(),
                    false,
                    SubtitleStyles::default()
                )
                .is_err());
            set_text(form.settings_hotkey, "");

            set_text(form.text_size, "9");
            assert!(form
                .apply(
                    &directory,
                    Channels::default(),
                    false,
                    SubtitleStyles::default()
                )
                .is_err());
            assert_eq!(Settings::read(&directory.join("hearclear.json"))?, saved);
            Ok(())
        })();
        if parent != 0 {
            unsafe { DestroyWindow(parent) };
        }
        let cleanup = fs::remove_dir_all(directory);
        result.and_then(|()| cleanup.map_err(Into::into))
    }
}
