use super::window::{control, set_text};
use hearclear::{
    hotkey::{Hotkey, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    radio::Channel,
    settings_layout, BlockPaint, Channels, Display, InkStyle, LyricsMode, NpcMode, PoliceDisplay,
    PoliceFeedMode, Result, Settings, SubtitleStyles, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY,
    DEFAULT_POLICE_IDLE_SECONDS, DEFAULT_POLICE_RECENT_LINES, LETTER_SPACING_RANGE, MAX_FONT_SIZE,
    MAX_POLICE_RECENT_LINES, MAX_SUBTITLE_OFFSET_MS, MIN_RENDERED_FONT_SIZE,
    POLICE_IDLE_SECONDS_RANGE,
};
use std::{
    collections::BTreeMap,
    ffi::{c_void, OsString},
    mem::{size_of, zeroed},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT},
        Graphics::Gdi::{
            EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
        },
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::{
            Controls::Dialogs::{
                ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT,
                CHOOSECOLORW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            Input::KeyboardAndMouse::{
                GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN,
                VK_SHIFT, VK_TAB,
            },
            Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS},
            WindowsAndMessaging::*,
        },
    },
};

/// 分组标题占一行。控件坐标是按"原来画框时"的留白排的（标题在最上面那 18 px），
/// 所以换成纯文字标题后每个控件的位置都不用动。
const GROUP_TITLE_HEIGHT: i32 = 18;

pub(super) const SAVE: usize = 201;
pub(super) const USE_LAYOUT: usize = 202;
pub(super) const BROWSE_LAYOUT: usize = 203;
pub(super) const BROWSE_RESOURCES: usize = 204;
pub(super) const FIT_TEXT: usize = 205;
const CHECKED: usize = 1;
pub(super) const FIRST_COLOR_PICKER: usize = 300;
pub(super) const LAST_COLOR_PICKER: usize = FIRST_COLOR_PICKER + 2 * Module::ALL.len() - 1;

pub(super) struct Preferences {
    controls: Vec<HWND>,
    /// 打开窗口时读到的设置。界面上没有入口的字段（比如全局字号）原样带回去，
    /// 保存时不会用默认值把它们盖掉。
    base: Settings,
    show_subtitles: HWND,
    display: HWND,
    language: HWND,
    bottom_margin: f64,
    use_layout: HWND,
    layout_file: HWND,
    resource_dir: HWND,
    layout_hint: HWND,
    settings_hotkey: HWND,
    toggle_hotkey: HWND,
    npc_mode: NpcMode,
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
        form.group([20, 54, 521, 120], "字幕显示")?;
        form.group([20, 187, 521, 168], "资源与布局")?;
        form.group([20, 366, 521, 93], "全局快捷键")?;
        let show_subtitles = form.checkbox(
            [34, 76, 475, 23],
            0,
            "默认显示字幕",
            settings.show_subtitles,
        )?;

        form.label(
            [34, settings_layout::combo_label_y(103), 113, 22],
            "显示方式",
        )?;
        let display = form.combo(
            [163, 103, 362, 110],
            &["中文优先", "仅显示原文", "中英双语"],
            display_index(settings.display),
        )?;
        form.label(
            [34, 138, 490, 22],
            "字号请在「配色与字号」页按区域设置（五个区域可以各不相同）。",
        )?;

        form.label(
            [34, settings_layout::combo_label_y(211), 113, 22],
            "数据库语言",
        )?;
        let language = form.combo(
            [163, 211, 362, 100],
            &["简体中文", "繁體中文"],
            usize::from(settings.language == "zh-Hant"),
        )?;
        form.label(
            [34, settings_layout::field_label_y(242), 113, 22],
            "GameSub 目录",
        )?;
        let resource_dir = form.edit(
            [163, 242, 271, 24],
            &settings.resource_dir.to_string_lossy(),
        )?;
        form.button([445, 241, 81, 26], BROWSE_RESOURCES, "浏览…")?;
        let use_layout = form.checkbox(
            [34, 268, 490, 22],
            USE_LAYOUT,
            "使用导入的 HUD 布局",
            settings.use_custom_layout,
        )?;
        let layout_text = settings
            .hud_layout_file
            .as_deref()
            .map(|path| path.to_string_lossy())
            .unwrap_or_default();
        let layout_file = form.edit([34, 291, 400, 24], &layout_text)?;
        set_cue(layout_file, "自动查找 hud-layout.json");
        form.button([445, 290, 81, 26], BROWSE_LAYOUT, "选择文件…")?;
        let layout_hint = form.label([34, 320, 487, 28], "")?;

        form.label(
            [34, settings_layout::field_label_y(390), 122, 22],
            "打开设置",
        )?;
        let settings_hotkey = form.hotkey([163, 390, 134, 24], settings.settings_hotkey)?;
        form.label(
            [319, settings_layout::field_label_y(390), 75, 22],
            "切换字幕",
        )?;
        let toggle_hotkey = form.hotkey([400, 390, 126, 24], settings.toggle_hotkey)?;
        form.label(
            [34, 426, 490, 22],
            "点击输入框后按组合键。退格或 Delete 清空。",
        )?;

        let page = Self {
            controls: form.controls,
            base: settings.clone(),
            show_subtitles,
            display,
            language,
            bottom_margin: settings.bottom_margin,
            use_layout,
            layout_file,
            resource_dir,
            layout_hint,
            settings_hotkey,
            toggle_hotkey,
            npc_mode: settings.npc_mode,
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
        channel_hotkeys: [Option<Hotkey>; Channel::ALL.len()],
        steady_lyrics: bool,
        media_stereo_filter: bool,
        npc_mode: NpcMode,
        subtitle_styles: SubtitleStyles,
    ) -> Result<Settings> {
        let mut settings = self.layout_settings();
        settings.show_subtitles = checked(self.show_subtitles);
        settings.channels = channels;
        settings.channel_hotkeys = Some(channel_hotkeys);
        settings.steady_lyrics = steady_lyrics;
        settings.media_stereo_filter = media_stereo_filter;
        settings.npc_mode = npc_mode;
        settings.subtitle_styles = subtitle_styles;
        settings.display = self.display_mode();
        settings.language = if current(self.language) == 1 {
            "zh-Hant"
        } else {
            "zh-Hans"
        }
        .into();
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

    pub fn is_hotkey_input(&self, input: HWND) -> bool {
        [self.settings_hotkey, self.toggle_hotkey].contains(&input)
    }

    pub fn refresh_layout(&self, directory: &Path) {
        let settings = self.layout_settings();
        if settings.use_custom_layout {
            match settings.load_hud_layout(directory) {
                Ok(Some(_)) => set_text(
                    self.layout_hint,
                    "已导入 HUD 布局。拖过的位置、缩放和换行宽度优先于布局文件。",
                ),
                Ok(None) => set_text(
                    self.layout_hint,
                    "未找到 HUD 布局文件，使用预设字号和位置。",
                ),
                Err(_) => set_text(
                    self.layout_hint,
                    "布局文件无法读取。请选择有效的 HUD 布局，或关闭自定义布局。",
                ),
            }
        } else {
            set_text(self.layout_hint, "位置可以在「位置预览」中调整。");
        }
    }

    pub fn preview_settings(
        &self,
        directory: &Path,
        styles: SubtitleStyles,
    ) -> (Settings, Option<HudLayout>) {
        let mut settings = self.layout_settings();
        settings.subtitle_styles = styles;
        settings.display = self.display_mode();
        let layout = settings
            .use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        (settings, layout)
    }

    fn layout_settings(&self) -> Settings {
        let layout_path = entered(self.layout_file);
        let resources = entered(self.resource_dir);
        Settings {
            resource_dir: PathBuf::from(resources.trim()),
            npc_mode: self.npc_mode,
            bottom_margin: self.bottom_margin,
            hud_layout_file: (!layout_path.trim().is_empty())
                .then(|| PathBuf::from(layout_path.trim())),
            use_custom_layout: checked(self.use_layout),
            ..self.base.clone()
        }
    }

    pub fn remember_npc_mode(&mut self, mode: NpcMode) {
        self.npc_mode = mode;
    }

    pub fn display_mode(&self) -> Display {
        match current(self.display) {
            1 => Display::Source,
            2 => Display::Bilingual,
            _ => Display::Translation,
        }
    }
}

const CHANNEL_NAMES: [&str; 4] = ["电台与播客", "音乐歌词", "路人对白", "警频播报"];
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

fn installed_fonts(window: HWND, directory: &Path) -> Vec<String> {
    unsafe extern "system" fn collect(
        font: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        target: LPARAM,
    ) -> i32 {
        let face = &(*font).lfFaceName;
        let end = face
            .iter()
            .position(|&code| code == 0)
            .unwrap_or(face.len());
        if end != 0 && face[0] != u16::from(b'@') {
            let name = String::from_utf16_lossy(&face[..end]);
            let fonts = &mut *(target as *mut BTreeMap<String, String>);
            fonts.entry(name.to_lowercase()).or_insert(name);
        }
        1
    }

    let mut fonts = BTreeMap::<String, String>::new();
    unsafe {
        let dc = GetDC(window);
        if dc != 0 {
            let mut filter: LOGFONTW = zeroed();
            filter.lfCharSet = DEFAULT_CHARSET;
            EnumFontFamiliesExW(
                dc,
                &filter,
                Some(collect),
                &mut fonts as *mut _ as LPARAM,
                0,
            );
            ReleaseDC(window, dc);
        }
    }
    let mut choices = vec![AUTO_FONT_FAMILY.into(), DEFAULT_FONT_FAMILY.into()];
    for (family, file) in [
        ("Source Han Sans SC", "SourceHanSansSC-Regular.otf"),
        ("Roboto Condensed", "RobotoCondensed-Regular.ttf"),
    ] {
        if directory.join("HearClear-fonts").join(file).is_file() {
            choices.push(family.into());
            fonts.remove(&family.to_lowercase());
        }
    }
    fonts.remove(&DEFAULT_FONT_FAMILY.to_lowercase());
    for name in PREFERRED_FONTS {
        choices.extend(fonts.remove(&name.to_lowercase()));
    }
    choices.extend(fonts.into_values());
    choices
}

pub(super) struct StylesPage {
    controls: Vec<HWND>,
    original: SubtitleStyles,
    displays: [HWND; 4],
    offsets: [HWND; 4],
    fonts: [HWND; Module::ALL.len()],
    spacing: [HWND; Module::ALL.len()],
    lyrics_mode: HWND,
}

impl StylesPage {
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
        let styles = &settings.subtitle_styles;
        let layout = settings
            .use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        form.group([20, 54, 521, 266], "分频道字体与语言")?;
        form.group([20, 330, 521, 82], "歌词")?;
        form.label([34, 78, 86, 22], "区域")?;
        form.label([126, 78, 140, 22], "字体")?;
        form.label([272, 78, 56, 22], "字间距")?;
        form.label([336, 78, 100, 22], "显示语言")?;
        form.label([442, 78, 84, 22], "同步（ms）")?;

        let mut fonts = [0; Module::ALL.len()];
        let mut spacing = [0; Module::ALL.len()];
        let installed = installed_fonts(parent, directory);
        let font_names: Vec<_> = installed.iter().map(String::as_str).collect();
        let mut displays = [0; 4];
        let mut offsets = [0; 4];
        let names = ["电台与播客", "音乐歌词", "路人对白", "警频播报", "警情卡"];
        for (i, block) in Module::ALL.into_iter().enumerate() {
            let style = styles.blocks.get(block);
            let y = 106 + i as i32 * 33;
            form.label(
                [
                    34,
                    settings_layout::field_label_y(y),
                    86,
                    settings_layout::LABEL_HEIGHT,
                ],
                names[i],
            )?;
            fonts[i] = form.font_combo(
                [126, y, 140, 235],
                style.font_family.as_deref(),
                &font_names,
            )?;
            spacing[i] = form.edit([272, y, 56, 24], &style.letter_spacing.to_string())?;
            if let Some(&channel) = Channel::ALL.get(i) {
                let style = styles.channel(channel);
                displays[i] = form.combo(
                    [336, y, 100, 130],
                    &[
                        global_display_label(settings.display),
                        "中文优先",
                        "仅显示原文",
                        "中英双语",
                    ],
                    style.display.map_or(0, |v| display_index(v) + 1),
                )?;
                offsets[i] = form.edit([442, y, 84, 24], &style.offset_ms.to_string())?;
            }
        }
        form.label(
            [34, 272, 493, 20],
            "自动字体按中英文选用，也可选系统字体。字间距 −2 至 12 px。",
        )?;
        form.label(
            [34, 296, 493, 20],
            "字幕同步范围 −5000 至 5000 毫秒。正数提前，负数延后。",
        )?;

        form.label(
            [
                34,
                settings_layout::combo_label_y(361),
                92,
                settings_layout::LABEL_HEIGHT,
            ],
            "歌词样式",
        )?;
        let lyrics_mode = form.combo(
            [126, 361, 401, 96],
            &["QQ 式滚动歌词", "单行歌词"],
            usize::from(styles.lyrics_mode(layout.as_ref()) == LyricsMode::SingleLine),
        )?;
        Ok(Self {
            controls: form.controls,
            original: styles.clone(),
            displays,
            offsets,
            fonts,
            spacing,
            lyrics_mode,
        })
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn preview_values(&self) -> SubtitleStyles {
        let mut styles = self.original.clone();
        styles.lyrics_mode = Some(if current(self.lyrics_mode) == 1 {
            LyricsMode::SingleLine
        } else {
            LyricsMode::Scroll
        });
        for (i, module) in Module::ALL.into_iter().enumerate() {
            let block = styles.blocks.get_mut(module);
            let name = entered(self.fonts[i]);
            let name = name.trim();
            block.font_family = if name.is_empty() || name == AUTO_FONT_FAMILY || name == "默认字体"
            {
                None
            } else {
                Some(name.into())
            };
            if let Ok(value) = parse_spacing(&entered(self.spacing[i])) {
                block.letter_spacing = value;
            }
        }
        styles
    }

    pub fn values(&self) -> Result<SubtitleStyles> {
        let styles = self.preview_values();
        for control in self.spacing {
            parse_spacing(&entered(control))?;
        }
        let mut blocks = [styles.radio, styles.music, styles.npc, styles.police];
        for (i, style) in blocks.iter_mut().enumerate() {
            style.display = match current(self.displays[i]) {
                1 => Some(Display::Translation),
                2 => Some(Display::Source),
                3 => Some(Display::Bilingual),
                _ => None,
            };
            style.offset_ms = entered(self.offsets[i])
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
        let [radio, music, npc, police] = blocks;
        Ok(SubtitleStyles {
            radio,
            music,
            npc,
            police,
            ..styles
        })
    }

    pub fn refresh_defaults(&self, display: Display) {
        let label: Vec<_> = global_display_label(display)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        for control in self.displays {
            let selected = current(control).max(0) as usize;
            unsafe {
                SendMessageW(control, CB_DELETESTRING, 0, 0);
                SendMessageW(control, CB_INSERTSTRING, 0, label.as_ptr() as isize);
                SendMessageW(control, CB_SETCURSEL, selected, 0);
            }
        }
        for (control, spacing) in self.fonts.into_iter().zip(self.spacing) {
            let family = entered(control);
            if family.trim().is_empty() || family == "默认字体" {
                set_text(control, AUTO_FONT_FAMILY);
            }
            if entered(spacing).trim().is_empty() {
                set_text(spacing, "0");
            }
        }
    }

    pub fn remember_saved_values(&mut self, styles: &SubtitleStyles) {
        self.original.clone_from(styles);
    }
}

pub(super) struct PolicePage {
    controls: Vec<HWND>,
    display: HWND,
    feed: HWND,
    recent_lines: HWND,
    idle_seconds: HWND,
}

impl PolicePage {
    pub fn create(parent: HWND, module: HINSTANCE, styles: &SubtitleStyles) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        form.group([20, 54, 521, 80], "显示内容")?;
        form.label(
            [34, settings_layout::combo_label_y(86), 122, 22],
            "警频模式",
        )?;
        let display = form.combo(
            [163, 86, 362, 106],
            &["只显示语音播报", "语音播报＋警情卡", "只显示警情卡"],
            match styles.police_display {
                PoliceDisplay::RadioOnly => 0,
                PoliceDisplay::RadioAndCard => 1,
                PoliceDisplay::CardOnly => 2,
            },
        )?;

        form.group([20, 149, 521, 136], "警频对话")?;
        form.label(
            [34, settings_layout::combo_label_y(181), 122, 22],
            "显示条数",
        )?;
        let feed = form.combo(
            [163, 181, 362, 100],
            &["单条（最新通报）", "多条（从底部滑入）"],
            usize::from(styles.police_feed == PoliceFeedMode::Recent),
        )?;
        form.label(
            [34, settings_layout::field_label_y(219), 122, 22],
            "多条最多保留",
        )?;
        let recent_lines = form.edit(
            [163, 219, 66, 24],
            &styles.recent_police_lines().to_string(),
        )?;
        form.label(
            [244, settings_layout::field_label_y(219), 250, 22],
            "条（2–12）",
        )?;
        form.label(
            [34, 252, 493, 22],
            "画面上实际显示的条数也取决于预览区域的高度。",
        )?;

        form.group([20, 300, 521, 126], "警情卡")?;
        form.label(
            [34, settings_layout::field_label_y(332), 122, 22],
            "翻页时长",
        )?;
        let idle_seconds = form.edit(
            [163, 332, 66, 24],
            &styles.police_idle_seconds().to_string(),
        )?;
        form.label(
            [244, settings_layout::field_label_y(332), 250, 22],
            "秒（10–90）",
        )?;
        form.label(
            [34, 368, 493, 44],
            "卡片内容多于一页时按这个节奏自动翻页（上限 18 秒）。\r\n\
卡片不会自己消失；字号和颜色在「配色与字号」页统一设置。",
        )?;
        Ok(Self {
            controls: form.controls,
            display,
            feed,
            recent_lines,
            idle_seconds,
        })
    }

    pub fn show(&self, visible: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn apply(&self, styles: &mut SubtitleStyles) -> Result<()> {
        let number =
            |control, range: std::ops::RangeInclusive<u8>, default, error: &'static str| {
                let text = entered(control);
                if text.trim().is_empty() {
                    return Ok(None);
                }
                let value = text
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|value| range.contains(value))
                    .ok_or(error)?;
                Ok::<_, &str>((value != default).then_some(value))
            };
        let recent_lines = number(
            self.recent_lines,
            2..=MAX_POLICE_RECENT_LINES,
            DEFAULT_POLICE_RECENT_LINES,
            "警频多条模式请输入 2 到 12 条。",
        )?;
        let idle_seconds = number(
            self.idle_seconds,
            POLICE_IDLE_SECONDS_RANGE,
            DEFAULT_POLICE_IDLE_SECONDS,
            "警情卡翻页时长请输入 10 到 90 秒。",
        )?;
        styles.police_recent_lines = recent_lines;
        styles.police_idle_seconds = idle_seconds;
        styles.police_feed = if current(self.feed) == 1 {
            PoliceFeedMode::Recent
        } else {
            PoliceFeedMode::Latest
        };
        styles.police_display = match current(self.display) {
            0 => PoliceDisplay::RadioOnly,
            2 => PoliceDisplay::CardOnly,
            _ => PoliceDisplay::RadioAndCard,
        };
        Ok(())
    }

    pub fn fill_defaults(&self, styles: &SubtitleStyles) {
        set_text(self.recent_lines, &styles.recent_police_lines().to_string());
        set_text(self.idle_seconds, &styles.police_idle_seconds().to_string());
    }
}

fn parse_spacing(value: &str) -> Result<i32> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(0);
    }
    value
        .parse::<i32>()
        .ok()
        .filter(|number| LETTER_SPACING_RANGE.contains(number))
        .ok_or_else(|| "字间距请输入 -2 到 12 之间的整数。".into())
}

pub(super) struct AppearancePage {
    controls: Vec<HWND>,
    rows: [[HWND; 6]; Module::ALL.len()],
    secondary: [HWND; 2],
    /// 警情卡标题字号（留空＝按正文字号自动排版）。
    heading: HWND,
    /// 「放不下时自动缩字」——作用于全部五个区域。
    fit: HWND,
    inherited: [InheritedAppearance; Module::ALL.len()],
}

#[derive(Clone, Copy, Default)]
struct InheritedAppearance {
    prefix_color: Option<[u8; 3]>,
    body_color: Option<[u8; 3]>,
    prefix_size: Option<i32>,
    body_size: Option<i32>,
    secondary_size: Option<i32>,
    heading_size: Option<i32>,
}

impl AppearancePage {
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
        // 列宽先算好：六个输入框加两个取色按钮，从 34 排到 482；段名组与正文组
        // 之间留 8 px 空档，视觉上就是两栏，不用画分隔线。
        const COLUMNS: [[i32; 2]; 6] = [
            [106, 66],
            [198, 44],
            [246, 44],
            [298, 66],
            [390, 44],
            [438, 44],
        ];
        const PICKERS: [i32; 2] = [174, 366];
        // 表头只在页顶出现一次，两节共用：省掉重复两遍的「颜色 / 不透明度 / 字号」。
        form.label([34, 54, 68, 20], "区域")?;
        form.label([106, 54, 192, 20], "段名／分组标题")?;
        form.label([298, 54, 184, 20], "正文")?;
        for (x, title) in [
            (126, "颜色"),
            (196, "不透明度"),
            (252, "字号"),
            (318, "颜色"),
            (388, "不透明度"),
            (444, "字号"),
        ] {
            form.label([x, 72, 56, 18], title)?;
        }
        form.group([20, 96, 521, 18], "字幕区域（对白与歌词）")?;
        let mut rows = [[0; 6]; Module::ALL.len()];
        for (i, row) in rows.iter_mut().take(3).enumerate() {
            let y = 118 + i as i32 * 30;
            form.label(
                [
                    34,
                    settings_layout::field_label_y(y),
                    68,
                    settings_layout::LABEL_HEIGHT,
                ],
                ["电台", "音乐", "路人对白"][i],
            )?;
            for (field, [x, width]) in row.iter_mut().zip(COLUMNS) {
                *field = form.edit([x, y, width, 24], "")?;
            }
            form.button([PICKERS[0], y, 20, 24], FIRST_COLOR_PICKER + i * 2, "…")?;
            form.button([PICKERS[1], y, 20, 24], FIRST_COLOR_PICKER + i * 2 + 1, "…")?;
            hint_appearance_row(row);
        }
        form.group([20, 200, 521, 18], "警频与警情卡")?;
        // 警频播报：段名/正文六格 + 时间列小字一号。
        let mut secondary = [0; 2];
        for (offset, area) in [3usize, 4].into_iter().enumerate() {
            let y = 224 + offset as i32 * 58;
            form.label(
                [
                    34,
                    settings_layout::field_label_y(y),
                    68,
                    settings_layout::LABEL_HEIGHT,
                ],
                ["警频播报", "警情卡"][offset],
            )?;
            for (field, [x, width]) in rows[area].iter_mut().zip(COLUMNS) {
                *field = form.edit([x, y, width, 24], "")?;
            }
            form.button([PICKERS[0], y, 20, 24], FIRST_COLOR_PICKER + area * 2, "…")?;
            form.button(
                [PICKERS[1], y, 20, 24],
                FIRST_COLOR_PICKER + area * 2 + 1,
                "…",
            )?;
            hint_appearance_row(&rows[area]);
            // 小字对齐「段名字号」那一列，标题对齐「正文字号」那一列。
            let under = y + 26;
            form.label(
                [
                    34,
                    settings_layout::field_label_y(under),
                    130,
                    settings_layout::LABEL_HEIGHT,
                ],
                ["时间列小字字号", "计时小字字号"][offset],
            )?;
            secondary[offset] = form.edit([246, under, 44, 24], "")?;
            set_cue(secondary[offset], "px");
        }
        let card_under = 224 + 58 + 26;
        form.label(
            [
                298,
                settings_layout::field_label_y(card_under),
                96,
                settings_layout::LABEL_HEIGHT,
            ],
            "卡片标题字号",
        )?;
        let heading = form.edit([438, card_under, 44, 24], "")?;
        set_cue(heading, "px");
        form.group([20, 344, 521, 18], "排版")?;
        let fit = form.checkbox(
            [34, 364, 493, 22],
            FIT_TEXT,
            "放不下时自动缩字（关掉＝严格按字号，多了换行或分页）",
            false,
        )?;
        // 说明放在最下面，四行，整行宽。
        form.label(
            [34, 392, 493, 68],
            "「段名」＝说话人／标题那一行；「正文」＝滚动字幕主体。\r\n\
「小字」＝时间列、年龄、标签与页码；「标题」只给警情卡顶部，留空＝正文 × 8/7。\r\n\
点「…」选色或输入 #RRGGBB；字号按 1080p 像素，清空＝回默认。",
        )?;

        let mut page = Self {
            controls: form.controls,
            rows,
            secondary,
            heading,
            fit,
            inherited: [InheritedAppearance::default(); Module::ALL.len()],
        };
        let layout = settings
            .use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        page.fill(settings, layout.as_ref());
        Ok(page)
    }

    pub fn fill(&mut self, settings: &Settings, layout: Option<&HudLayout>) {
        for (i, area) in Module::ALL.into_iter().enumerate() {
            let block = settings.subtitle_styles.blocks.get(area);
            let panel = HudPanel::place(area, [1920, 1080], settings, layout);
            let [[pb, pg, pr], [bb, bg, br]] = area.default_inks();
            let prefix_color = block.paint.prefix.color.unwrap_or([pr, pg, pb]);
            let body_color = block.paint.body.color.unwrap_or([br, bg, bb]);
            self.inherited[i] = InheritedAppearance {
                prefix_color: block.paint.prefix.color.is_none().then_some(prefix_color),
                body_color: block.paint.body.color.is_none().then_some(body_color),
                prefix_size: block
                    .paint
                    .prefix_size
                    .is_none()
                    .then_some(panel.prefix_size),
                body_size: block.text_size.is_none().then_some(panel.font_size),
                secondary_size: block
                    .secondary_text_size
                    .is_none()
                    .then_some(panel.secondary_size),
                heading_size: block
                    .heading_text_size
                    .is_none()
                    .then_some(panel.heading_size),
            };
            let values = [
                format_color(prefix_color),
                block.paint.prefix.opacity.to_string(),
                panel.prefix_size.to_string(),
                format_color(body_color),
                block.paint.body.opacity.to_string(),
                panel.font_size.to_string(),
            ];
            for (control, value) in self.rows[i].into_iter().zip(values) {
                set_text(control, &value);
            }
            if let Some(index) = [Module::PoliceRadio, Module::PoliceStatus]
                .iter()
                .position(|&module| module == area)
            {
                set_text(self.secondary[index], &panel.secondary_size.to_string());
            }
            if area == Module::PoliceStatus {
                set_text(
                    self.heading,
                    &block
                        .heading_text_size
                        .map_or_else(|| panel.heading_size.to_string(), |size| size.to_string()),
                );
            }
        }
        // 任一区域开着就显示为勾选：五个区域不一致时，显示未勾选会让下一次
        // 保存把它们全部关掉。
        set_checked(
            self.fit,
            Module::ALL
                .iter()
                .any(|area| settings.subtitle_styles.blocks.get(*area).fit_text()),
        );
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn choose_color(&mut self, owner: HWND, id: usize) {
        let index = id - FIRST_COLOR_PICKER;
        let control = self.rows[index / 2][(index % 2) * 3];
        let [prefix, body] = Module::ALL[index / 2].default_inks();
        let [default_b, default_g, default_r] = if index % 2 == 0 { prefix } else { body };
        let [r, g, b] = parse_color(&entered(control))
            .ok()
            .flatten()
            .unwrap_or([default_r, default_g, default_b]);
        let mut custom = [0u32; 16];
        let mut request = CHOOSECOLORW {
            lStructSize: size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: owner,
            rgbResult: u32::from_le_bytes([r, g, b, 0]),
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_RGBINIT | CC_FULLOPEN,
            ..unsafe { zeroed() }
        };
        if unsafe { ChooseColorW(&mut request) } != 0 {
            let [r, g, b, _] = request.rgbResult.to_le_bytes();
            if index % 2 == 0 {
                self.inherited[index / 2].prefix_color = None;
            } else {
                self.inherited[index / 2].body_color = None;
            }
            set_text(control, &format_color([r, g, b]));
        }
    }

    pub fn apply(&self, styles: &mut SubtitleStyles) -> Result<()> {
        let mut blocks = styles.blocks.clone();
        let mut legacy_lyrics = styles.lyrics_size;
        for ((area, row), inherited) in Module::ALL.into_iter().zip(self.rows).zip(self.inherited) {
            let [prefix_color, prefix_opacity, prefix_size, body_color, body_opacity, body_size] =
                row.map(entered);
            let opacity = |value: &str| -> Result<u8> {
                value
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|value| *value <= 100)
                    .ok_or_else(|| "不透明度请输入 0 到 100 之间的整数。".into())
            };
            let style = blocks.get_mut(area);
            style.paint = BlockPaint {
                prefix: InkStyle {
                    color: parse_color(&prefix_color)?
                        .filter(|color| Some(*color) != inherited.prefix_color),
                    opacity: opacity(&prefix_opacity)?,
                },
                body: InkStyle {
                    color: parse_color(&body_color)?
                        .filter(|color| Some(*color) != inherited.body_color),
                    opacity: opacity(&body_opacity)?,
                },
                prefix_size: parse_size(
                    &prefix_size,
                    MIN_RENDERED_FONT_SIZE,
                    MAX_FONT_SIZE,
                    inherited.prefix_size,
                )?,
            };
            style.text_size = parse_size(
                &body_size,
                MIN_RENDERED_FONT_SIZE,
                MAX_FONT_SIZE,
                inherited.body_size,
            )?;
            if let Some(index) = [Module::PoliceRadio, Module::PoliceStatus]
                .iter()
                .position(|&module| module == area)
            {
                style.secondary_text_size = parse_size(
                    &entered(self.secondary[index]),
                    MIN_RENDERED_FONT_SIZE,
                    MAX_FONT_SIZE,
                    inherited.secondary_size,
                )?;
            }
            if area == Module::PoliceStatus {
                style.heading_text_size = parse_size(
                    &entered(self.heading),
                    MIN_RENDERED_FONT_SIZE,
                    MAX_FONT_SIZE,
                    inherited.heading_size,
                )?;
            }
            // 五个区域共用这一个开关。只写在界面上真的改过的区域上，免得
            // 各区域原本不一致时被一次保存统统改成同一个值。
            let fit = checked(self.fit);
            if style.fit_text() != fit {
                style.fit_text = Some(fit);
            }
            // 歌词字号优先取旧的 `lyrics_size`；只要在这一页动过歌词，
            // 就把旧字段清掉，否则「恢复默认」对它不起作用。
            if area == Module::Lyrics {
                legacy_lyrics = None;
            }
        }
        styles.blocks = blocks;
        styles.lyrics_size = legacy_lyrics;
        Ok(())
    }
}

fn format_color([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// 六个格子的灰字提示：色值、百分比、像素。空格子看这行就够了，
/// 表头也就不用挤两行小字。
fn hint_appearance_row(row: &[HWND; 6]) {
    for (index, &field) in row.iter().enumerate() {
        set_cue(
            field,
            match index % 3 {
                0 => "#RRGGBB",
                1 => "0–100",
                _ => "px",
            },
        );
    }
}

fn parse_color(value: &str) -> Result<Option<[u8; 3]>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("颜色请输入六位十六进制色值，例如 #EAD09A。".into());
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16)?.to_be_bytes();
    Ok(Some([r, g, b]))
}

fn parse_size(value: &str, min: i32, max: i32, inherited: Option<i32>) -> Result<Option<i32>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let parsed = value.parse::<i32>().ok();
    if inherited.is_some() && parsed == inherited {
        return Ok(None);
    }
    parsed
        .filter(|size| (min..=max).contains(size))
        .map(Some)
        .ok_or_else(|| format!("字号请输入 {min} 到 {max} 之间的整数。").into())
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

    /// 分组标题。这里原本放的是 `BS_GROUPBOX`：经典外观画一圈刻线、视觉样式画
    /// 一圈浅色描边，深色底上那就是"贴了一块纸"。现在只留一行标题，分组靠
    /// 留白和标题本身表达，整个页面只有一个底色。
    fn group(&mut self, bounds: [i32; 4], text: &str) -> Result<HWND> {
        let [x, y, width, _] = bounds;
        self.label([x, y, width.min(320), GROUP_TITLE_HEIGHT], text)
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

    fn hotkey(&mut self, bounds: [i32; 4], shortcut: Option<Hotkey>) -> Result<HWND> {
        let hwnd = hotkey_input(self.parent, self.module, bounds, shortcut)?;
        self.controls.push(hwnd);
        Ok(hwnd)
    }

    fn font_combo(
        &mut self,
        bounds: [i32; 4],
        family: Option<&str>,
        options: &[&str],
    ) -> Result<HWND> {
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32,
            bounds,
            0,
            "",
        )?;
        unsafe { SendMessageW(control, CB_LIMITTEXT, 31, 0) };
        unsafe { SendMessageW(control, CB_SETDROPPEDWIDTH, 260, 0) };
        Self::populate_combo(control, options, 0)?;
        if let Some(family) = family {
            set_text(control, family);
        }
        Ok(control)
    }

    fn combo(&mut self, bounds: [i32; 4], options: &[&str], selected: usize) -> Result<HWND> {
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            bounds,
            0,
            "",
        )?;
        Self::populate_combo(control, options, selected)?;
        Ok(control)
    }

    fn populate_combo(control: HWND, options: &[&str], selected: usize) -> Result<()> {
        for option in options {
            let text: Vec<_> = option.encode_utf16().chain(Some(0)).collect();
            if unsafe { SendMessageW(control, CB_ADDSTRING, 0, text.as_ptr() as isize) } < 0 {
                return Err("无法填充设置选项。".into());
            }
        }
        unsafe { SendMessageW(control, CB_SETCURSEL, selected, 0) };
        Ok(())
    }
}

fn display_index(display: Display) -> usize {
    match display {
        Display::Translation => 0,
        Display::Source => 1,
        Display::Bilingual => 2,
    }
}

fn global_display_label(display: Display) -> &'static str {
    match display {
        Display::Translation => "全局·中文优先",
        Display::Source => "全局·原文",
        Display::Bilingual => "全局·双语",
    }
}

pub(super) fn dropdown(
    parent: HWND,
    module: HINSTANCE,
    bounds: [i32; 4],
    options: &[&str],
    selected: usize,
) -> Result<HWND> {
    let control = control(
        parent,
        module,
        w!("COMBOBOX"),
        WS_TABSTOP | CBS_DROPDOWNLIST as u32,
        bounds,
        0,
        "",
    )?;
    Form::populate_combo(control, options, selected)?;
    Ok(control)
}

pub(super) fn current(control: HWND) -> LRESULT {
    unsafe { SendMessageW(control, CB_GETCURSEL, 0, 0) }
}

fn checked(control: HWND) -> bool {
    unsafe { SendMessageW(control, BM_GETCHECK, 0, 0) == CHECKED as isize }
}

pub(super) fn set_checked(control: HWND, value: bool) {
    unsafe { SendMessageW(control, BM_SETCHECK, usize::from(value), 0) };
}

pub(super) fn hotkey_input(
    parent: HWND,
    module: HINSTANCE,
    bounds: [i32; 4],
    shortcut: Option<Hotkey>,
) -> Result<HWND> {
    let text = shortcut.map(|key| key.to_string()).unwrap_or_default();
    let hwnd = control(
        parent,
        module,
        w!("EDIT"),
        WS_TABSTOP | WS_BORDER | (ES_AUTOHSCROLL | ES_READONLY) as u32,
        bounds,
        0,
        &text,
    )?;
    set_cue(hwnd, "已停用");
    Ok(hwnd)
}

fn set_cue(hwnd: HWND, hint: &str) {
    use windows_sys::Win32::UI::Controls::EM_SETCUEBANNER;
    let hint: Vec<_> = hint.encode_utf16().chain(Some(0)).collect();
    unsafe { SendMessageW(hwnd, EM_SETCUEBANNER, 0, hint.as_ptr() as isize) };
}

pub(super) fn capture_hotkey(message: &MSG) -> bool {
    let key = message.wParam as u16;
    let down = |key| unsafe { GetKeyState(i32::from(key)) < 0 };
    if matches!(key, VK_TAB | VK_ESCAPE) || down(VK_LWIN) || down(VK_RWIN) {
        return false;
    }
    if message.lParam & (1 << 30) != 0 {
        return true;
    }

    let modifiers = Modifiers {
        ctrl: down(VK_CONTROL),
        shift: down(VK_SHIFT),
        alt: down(VK_MENU),
    };
    if matches!(key, VK_BACK | VK_DELETE) && modifiers == Modifiers::default() {
        set_text(message.hwnd, "");
    } else if let Ok(hotkey) = Hotkey::from_virtual_key(key, modifiers) {
        set_text(message.hwnd, &hotkey.to_string());
    }
    true
}

pub(super) fn read_hotkey(control: HWND, label: &str) -> Result<Option<Hotkey>> {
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
            let initial = Settings {
                bottom_margin: 0.125,
                // 界面上没有全局字号的入口：保存后必须原样留着，不能被默认值盖掉。
                text_size: 36,
                ..Settings::default()
            };
            let form = Preferences::create(parent, module, &initial, &directory)?;
            let styles = StylesPage::create(parent, module, &initial, &directory)?;
            let police = PolicePage::create(parent, module, &initial.subtitle_styles)?;
            let mut police_styles = styles.values()?;
            assert_eq!(entered(police.recent_lines), "6");
            assert_eq!(entered(police.idle_seconds), "25");
            set_text(police.recent_lines, "9");
            set_text(police.idle_seconds, "35");
            police.apply(&mut police_styles)?;
            assert_eq!(police_styles.recent_police_lines(), 9);
            assert_eq!(police_styles.police_idle_seconds(), 35);
            set_text(police.recent_lines, "13");
            assert!(police.apply(&mut police_styles).is_err());
            set_text(police.recent_lines, "6");
            set_text(police.idle_seconds, "91");
            assert!(police.apply(&mut police_styles).is_err());
            assert!(styles
                .spacing
                .into_iter()
                .all(|input| entered(input) == "0"));
            set_text(styles.spacing[0], "4");
            assert_eq!(styles.values()?.blocks.dialogue.letter_spacing, 4);
            assert_eq!(styles.values()?.blocks.lyrics.letter_spacing, 0);
            set_text(styles.spacing[0], "13");
            assert!(styles.values().is_err());
            set_text(styles.spacing[0], "");
            assert_eq!(styles.values()?.blocks.dialogue.letter_spacing, 0);
            let mut appearance = AppearancePage::create(parent, module, &initial, &directory)?;
            // 基础字号是 36（下面那一段「全局字号不被覆盖」就靠它），
            // 前缀字号按 4/5 派生，所以这里看到的是 28 / 36。
            assert_eq!(
                appearance.rows[0].map(entered),
                ["#F38DBD", "100", "28", "#FBFBFB", "100", "36"]
            );
            assert!(appearance
                .rows
                .into_iter()
                .flatten()
                .all(|input| !entered(input).is_empty()));
            let mut draft = initial.subtitle_styles.clone();
            appearance.apply(&mut draft)?;
            assert_eq!(draft.blocks, initial.subtitle_styles.blocks);
            assert!(appearance
                .secondary
                .into_iter()
                .all(|input| !entered(input).is_empty()));
            // 填一个和继承值不同的数才算"改过"：填成继承来的那个数等于清空。
            set_text(appearance.secondary[0], "25");
            set_text(appearance.secondary[1], "21");
            appearance.apply(&mut draft)?;
            assert_eq!(draft.blocks.police_radio.secondary_text_size, Some(25));
            assert_eq!(draft.blocks.police_status.secondary_text_size, Some(21));
            set_text(appearance.rows[0][0], "#998877");
            appearance.apply(&mut draft)?;
            assert_eq!(
                draft.blocks.dialogue.paint.prefix.color,
                Some([153, 136, 119])
            );
            let changed = Settings {
                text_size: 36,
                subtitle_styles: draft,
                ..initial.clone()
            };
            appearance.fill(&changed, None);
            assert_eq!(entered(appearance.rows[0][0]), "#998877");
            assert_eq!(entered(appearance.rows[0][2]), "28");
            assert_eq!(entered(appearance.rows[0][5]), "36");
            set_checked(form.show_subtitles, false);
            set_checked(form.use_layout, false);
            unsafe {
                SendMessageW(form.display, CB_SETCURSEL, 2, 0);
                SendMessageW(form.language, CB_SETCURSEL, 1, 0);
            }
            set_text(form.resource_dir, "字幕库");
            set_text(form.settings_hotkey, "");
            set_text(form.toggle_hotkey, "shift + ctrl + f23");
            let saved = form.apply(
                &directory,
                Channels::default(),
                Settings::default().channel_hotkeys(),
                false,
                false,
                initial.npc_mode,
                initial.subtitle_styles.clone(),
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
                    Settings::default().channel_hotkeys(),
                    false,
                    false,
                    initial.npc_mode,
                    initial.subtitle_styles.clone()
                )
                .is_err());
            set_text(form.settings_hotkey, "");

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
