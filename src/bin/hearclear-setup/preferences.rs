use super::window::{control, set_text};
use hearclear::{
    hotkey::{Hotkey, Modifiers},
    hud_layout::{HudLayout, Module},
    radio::Channel,
    BlockPaint, Channels, Display, InkStyle, LyricsMode, PoliceDisplay, PoliceFeedMode, Result,
    Settings, SubtitleStyles, DEFAULT_FONT_FAMILY, MAX_SUBTITLE_OFFSET_MS,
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
                ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT,
                CHOOSECOLORW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LWIN,
                VK_MENU, VK_RWIN, VK_SHIFT, VK_TAB,
            },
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
pub(super) const FIRST_COLOR_PICKER: usize = 300;
pub(super) const LAST_COLOR_PICKER: usize = FIRST_COLOR_PICKER + 2 * Module::ALL.len() - 1;

pub(super) struct Preferences {
    controls: Vec<HWND>,
    show_subtitles: HWND,
    display: HWND,
    language: HWND,
    text_size: HWND,
    bottom_margin: f64,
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

        form.label([20, 166, 122, 22], "默认字号")?;
        let text_size = form.edit([151, 162, 83, 24], &settings.text_size.to_string())?;
        form.label([244, 166, 300, 22], "16–72 px（以 1080p 为基准）")?;
        let use_layout = form.checkbox(
            [20, 209, 510, 24],
            USE_LAYOUT,
            "使用导入的 HUD 布局",
            settings.use_custom_layout,
        )?;
        let layout_text = settings
            .hud_layout_file
            .as_deref()
            .map(|path| path.to_string_lossy())
            .unwrap_or_default();
        let layout_file = form.edit([20, 238, 420, 25], &layout_text)?;
        form.button([451, 237, 90, 26], BROWSE_LAYOUT, "选择文件…")?;
        let layout_hint = form.label([20, 268, 527, 32], "")?;

        form.label([20, 304, 122, 22], "GameSub 目录")?;
        let resource_dir = form.edit(
            [151, 300, 289, 25],
            &settings.resource_dir.to_string_lossy(),
        )?;
        form.button([451, 299, 90, 26], BROWSE_RESOURCES, "浏览…")?;

        form.label([20, 342, 122, 22], "打开设置快捷键")?;
        let settings_hotkey = form.hotkey([151, 338, 390, 25], settings.settings_hotkey)?;
        form.label([20, 376, 122, 22], "切换字幕快捷键")?;
        let toggle_hotkey = form.hotkey([151, 372, 390, 25], settings.toggle_hotkey)?;
        form.label(
            [20, 404, 521, 25],
            "点击输入框后按下组合键。按退格键或 Delete 可清空。",
        )?;

        let page = Self {
            controls: form.controls,
            show_subtitles,
            display,
            language,
            text_size,
            bottom_margin: settings.bottom_margin,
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
        channel_hotkeys: [Option<Hotkey>; Channel::ALL.len()],
        steady_lyrics: bool,
        subtitle_styles: SubtitleStyles,
    ) -> Result<Settings> {
        let mut settings = self.layout_settings();
        settings.show_subtitles = checked(self.show_subtitles);
        settings.channels = channels;
        settings.channel_hotkeys = Some(channel_hotkeys);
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
        let active = if settings.use_custom_layout {
            match settings.load_hud_layout(directory) {
                Ok(Some(_)) => {
                    set_text(
                        self.layout_hint,
                        "已导入 HUD 布局。拖动过的区域优先使用预览中保存的位置。",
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
                "位置可以在「位置预览」中调整。",
            );
            false
        };
        unsafe {
            EnableWindow(self.text_size, i32::from(!active));
        }
    }

    pub fn preview_settings(
        &self,
        directory: &Path,
        styles: SubtitleStyles,
    ) -> (Settings, Option<HudLayout>) {
        let mut settings = self.layout_settings();
        settings.subtitle_styles = styles;
        settings.display = match current(self.display) {
            1 => Display::Source,
            2 => Display::Bilingual,
            _ => Display::Translation,
        };
        if let Ok(size) = entered(self.text_size).trim().parse::<i32>() {
            if (16..=72).contains(&size) {
                settings.text_size = size;
            }
        }
        let layout = settings.use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        (settings, layout)
    }

    fn layout_settings(&self) -> Settings {
        let layout_path = entered(self.layout_file);
        let resources = entered(self.resource_dir);
        Settings {
            resource_dir: PathBuf::from(resources.trim()),
            bottom_margin: self.bottom_margin,
            hud_layout_file: (!layout_path.trim().is_empty())
                .then(|| PathBuf::from(layout_path.trim())),
            use_custom_layout: checked(self.use_layout),
            ..Settings::default()
        }
    }
}

const CHANNEL_NAMES: [&str; 4] = ["电台与播客", "音乐歌词", "路人对白", "警频播报"];
const FONT_OPTIONS: [&str; 7] = [
    "默认字体",
    DEFAULT_FONT_FAMILY,
    "SimHei",
    "SimSun",
    "DengXian",
    "Segoe UI",
    "Arial",
];

pub(super) struct StylesPage {
    controls: Vec<HWND>,
    original: SubtitleStyles,
    displays: [HWND; 4],
    offsets: [HWND; 4],
    fonts: [HWND; Module::ALL.len()],
    lyrics_mode: HWND,
    police_display: HWND,
    police_feed: HWND,
}

impl StylesPage {
    pub fn create(parent: HWND, module: HINSTANCE, settings: &Settings, directory: &Path) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        let styles = &settings.subtitle_styles;
        let layout = settings.use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        form.label([20, 64, 98, 22], "区域")?;
        form.label([120, 64, 204, 22], "字体")?;
        form.label([346, 64, 105, 22], "显示语言")?;
        form.label([457, 64, 84, 22], "同步（ms）")?;

        let mut fonts = [0; Module::ALL.len()];
        let mut displays = [0; 4];
        let mut offsets = [0; 4];
        let names = ["电台与播客", "音乐歌词", "路人对白", "警频播报", "警情卡"];
        for (i, block) in Module::ALL.into_iter().enumerate() {
            let style = styles.blocks.get(block);
            let y = 92 + i as i32 * 37;
            form.label([20, y + 4, 98, 24], names[i])?;
            fonts[i] = form.font_combo([120, y, 204, 174], style.font_family.as_deref())?;
            if let Some(&channel) = Channel::ALL.get(i) {
                let style = styles.channel(channel);
                displays[i] = form.combo(
                    [346, y, 105, 130],
                    &["跟随全局", "中文优先", "仅显示原文", "双语"],
                    style.display.map_or(0, |v| display_index(v) + 1),
                )?;
                offsets[i] = form.edit([457, y, 84, 24], &style.offset_ms.to_string())?;
            }
        }
        form.label(
            [20, 287, 521, 20],
            "可选择字体或输入已安装的字体名。字号和颜色在「配色与前缀」调整。",
        )?;
        form.label(
            [20, 311, 521, 20],
            "字幕同步范围 −5000 至 5000 毫秒。正数提前，负数延后。",
        )?;

        form.label([20, 348, 95, 24], "歌词样式")?;
        let lyrics_mode = form.combo(
            [120, 344, 421, 96],
            &["QQ 式滚动歌词", "单行歌词"],
            usize::from(styles.lyrics_mode(layout.as_ref()) == LyricsMode::SingleLine),
        )?;
        form.label([20, 386, 95, 24], "警频模式")?;
        let police_display = form.combo(
            [120, 382, 421, 96],
            &["只显示语音播报", "语音播报＋警情卡"],
            usize::from(styles.police_display == PoliceDisplay::RadioAndCard),
        )?;
        form.label([20, 424, 95, 24], "警情条数")?;
        let police_feed = form.combo(
            [120, 420, 421, 98],
            &["单条（最新通报）", "多条（最近三条通报）"],
            usize::from(styles.police_feed == PoliceFeedMode::Recent),
        )?;
        Ok(Self {
            controls: form.controls,
            original: styles.clone(),
            displays,
            offsets,
            fonts,
            lyrics_mode,
            police_display,
            police_feed,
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
        styles.police_feed = if current(self.police_feed) == 1 {
            PoliceFeedMode::Recent
        } else {
            PoliceFeedMode::Latest
        };
        for (i, module) in Module::ALL.into_iter().enumerate() {
            let block = styles.blocks.get_mut(module);
            let name = entered(self.fonts[i]);
            let name = name.trim();
            block.font_family = (!name.is_empty() && name != FONT_OPTIONS[0]).then(|| name.into());
        }
        styles
    }

    pub fn values(&self) -> Result<SubtitleStyles> {
        let styles = self.preview_values();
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
                .filter(|offset| (-MAX_SUBTITLE_OFFSET_MS..=MAX_SUBTITLE_OFFSET_MS).contains(offset))
                .ok_or_else(|| {
                    format!("{}的时间微调请输入 -5000 到 5000 之间的整数。", CHANNEL_NAMES[i])
                })?;
        }
        let [radio, music, npc, police] = blocks;
        let police_display = if current(self.police_display) == 0 {
            PoliceDisplay::RadioOnly
        } else {
            PoliceDisplay::RadioAndCard
        };
        Ok(SubtitleStyles { radio, music, npc, police, police_display, ..styles })
    }
}

pub(super) struct AppearancePage {
    controls: Vec<HWND>,
    rows: [[HWND; 6]; Module::ALL.len()],
}

impl AppearancePage {
    pub fn create(parent: HWND, module: HINSTANCE, settings: &Settings) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        form.label([20, 88, 75, 22], "区域")?;
        form.label([103, 60, 203, 22], "前缀／图标")?;
        form.label([326, 60, 216, 22], "正文")?;
        let columns = [
            [103, 68],
            [202, 53],
            [264, 51],
            [326, 68],
            [425, 53],
            [487, 54],
        ];
        for (column, title) in
            columns
                .iter()
                .zip(["颜色", "不透明度", "大小", "颜色", "不透明度", "字号"])
        {
            form.label([column[0], 88, column[1] + 10, 22], title)?;
        }
        let styles = &settings.subtitle_styles;
        let mut rows = [[0; 6]; Module::ALL.len()];
        for (i, area) in Module::ALL.into_iter().enumerate() {
            let y = 116 + i as i32 * 40;
            form.label(
                [20, y + 4, 78, 22],
                ["电台", "音乐", "路人对白", "警频播报", "警情卡"][i],
            )?;
            let block = styles.blocks.get(area);
            let size = if area == Module::Lyrics {
                block.text_size.or(styles.lyrics_size)
            } else {
                block.text_size
            };
            let values = [
                format_color(block.paint.prefix.color),
                block.paint.prefix.opacity.to_string(),
                block
                    .paint
                    .prefix_size
                    .map(|size| size.to_string())
                    .unwrap_or_default(),
                format_color(block.paint.body.color),
                block.paint.body.opacity.to_string(),
                size.map(|size| size.to_string()).unwrap_or_default(),
            ];
            for (j, ([x, width], value)) in columns.into_iter().zip(&values).enumerate() {
                rows[i][j] = form.edit([x, y, width, 24], value)?;
            }
            form.button([174, y, 23, 24], FIRST_COLOR_PICKER + i * 2, "…")?;
            form.button([397, y, 23, 24], FIRST_COLOR_PICKER + i * 2 + 1, "…")?;
        }
        form.label(
            [20, 329, 521, 35],
            "颜色可用「…」选取，也可输入 #RRGGBB。留空沿用各区域默认颜色。",
        )?;
        form.label(
            [20, 369, 521, 35],
            "不透明度 0–100%。前缀 10–120 px，正文 16–72 px。大小留空沿用默认。",
        )?;
        form.label(
            [20, 409, 521, 28],
            "音乐的前缀只显示音符。切到「位置预览」查看效果。",
        )?;
        Ok(Self {
            controls: form.controls,
            rows,
        })
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn choose_color(&self, owner: HWND, id: usize) {
        let index = id - FIRST_COLOR_PICKER;
        let control = self.rows[index / 2][(index % 2) * 3];
        let [r, g, b] = parse_color(&entered(control))
            .ok()
            .flatten()
            .unwrap_or([235, 238, 244]);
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
            set_text(control, &format_color(Some([r, g, b])));
        }
    }

    pub fn apply(&self, styles: &mut SubtitleStyles) -> Result<()> {
        let mut blocks = styles.blocks.clone();
        for (area, row) in Module::ALL.into_iter().zip(self.rows) {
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
                    color: parse_color(&prefix_color)?,
                    opacity: opacity(&prefix_opacity)?,
                },
                body: InkStyle {
                    color: parse_color(&body_color)?,
                    opacity: opacity(&body_opacity)?,
                },
                prefix_size: parse_size(&prefix_size, 10, 120)?,
            };
            style.text_size = parse_size(&body_size, 16, 72)?;
        }
        styles.blocks = blocks;
        styles.lyrics_size = None;
        Ok(())
    }
}

fn format_color(color: Option<[u8; 3]>) -> String {
    color
        .map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}"))
        .unwrap_or_default()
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

fn parse_size(value: &str, min: i32, max: i32) -> Result<Option<i32>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<i32>()
        .ok()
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

    fn font_combo(&mut self, bounds: [i32; 4], family: Option<&str>) -> Result<HWND> {
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32,
            bounds,
            0,
            "",
        )?;
        unsafe { SendMessageW(control, CB_LIMITTEXT, 31, 0) };
        Self::populate_combo(control, &FONT_OPTIONS, 0)?;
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

fn current(control: HWND) -> LRESULT {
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
    control(
        parent,
        module,
        w!("EDIT"),
        WS_TABSTOP | WS_BORDER | (ES_AUTOHSCROLL | ES_READONLY) as u32,
        bounds,
        0,
        &text,
    )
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
            let initial = Settings { bottom_margin: 0.125, ..Settings::default() };
            let form = Preferences::create(parent, module, &initial, &directory)?;
            set_checked(form.show_subtitles, false);
            set_checked(form.use_layout, false);
            unsafe {
                SendMessageW(form.display, CB_SETCURSEL, 2, 0);
                SendMessageW(form.language, CB_SETCURSEL, 1, 0);
            }
            set_text(form.text_size, "36");
            set_text(form.resource_dir, "字幕库");
            set_text(form.settings_hotkey, "");
            set_text(form.toggle_hotkey, "shift + ctrl + f23");
            let saved = form.apply(
                &directory,
                Channels::default(),
                Settings::default().channel_hotkeys(),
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
                    Settings::default().channel_hotkeys(),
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
                    Settings::default().channel_hotkeys(),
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
