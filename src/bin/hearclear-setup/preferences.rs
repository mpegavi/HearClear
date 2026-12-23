use super::{
    theme, ui,
    window::{control, set_text},
};
use hearclear::{
    hotkey::{Hotkey, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    parse_music_note,
    radio::Channel,
    settings_layout, BlockPaint, CaptionHistory, Channels, Display, InkStyle, LyricsMode, NpcMode,
    PoliceCardStyle, PoliceDisplay, PoliceFeedMode, Result, Settings, SubtitleStyles,
    AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY, DEFAULT_POLICE_CARD_WIDTH, DEFAULT_POLICE_RECENT_LINES,
    LETTER_SPACING_RANGE, MAX_FONT_SIZE, MAX_POLICE_RECENT_LINES, MAX_SUBTITLE_OFFSET_MS,
    MAX_UPSTREAM_CAPTION_LINES, MIN_POLICE_RECENT_LINES, MIN_RENDERED_FONT_SIZE,
    POLICE_CARD_WIDTH_RANGE, RECOMMENDED_FONT_FAMILY, RECOMMENDED_LATIN_FONT_FAMILY,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{c_void, OsString},
    mem::{size_of, zeroed},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::Mutex,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, RECT},
        Graphics::Gdi::{
            AddFontResourceExW, CreateSolidBrush, DeleteObject, DrawFocusRect, DrawTextW,
            EnumFontFamiliesExW, FillRect, GetDC, InvalidateRect, ReleaseDC, SelectObject,
            SetBkMode, SetTextColor, DEFAULT_CHARSET, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT,
            DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FR_PRIVATE, LOGFONTW, TEXTMETRICW, TRANSPARENT,
        },
        System::{
            Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
            SystemServices::SS_OWNERDRAW,
        },
        UI::{
            Controls::{
                Dialogs::{
                    ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT,
                    CHOOSECOLORW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
                    OPENFILENAMEW,
                },
                DRAWITEMSTRUCT, ODS_COMBOBOXEDIT, ODS_SELECTED, ODT_BUTTON, ODT_COMBOBOX,
                ODT_STATIC,
            },
            Input::KeyboardAndMouse::{
                EnableWindow, GetFocus, GetKeyState, VK_BACK, VK_CONTROL,
                VK_DELETE, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_TAB,
            },
            Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS},
            WindowsAndMessaging::*,
        },
    },
};

/// 「警情与警频外观」下拉框的控件号：切换外观时要通知窗口，
/// 让只属于原版常驻卡/原版警频的「显示条数」「多条最多保留」跟着启用或停用。
pub(super) const POLICE_CARD_STYLE_COMBO: usize = 115;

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
/// 五个字体下拉框的控件 ID（400–404，避开 100–309）。
pub(super) const FIRST_FONT_COMBO: usize = 400;
pub(super) const LAST_FONT_COMBO: usize = FIRST_FONT_COMBO + Module::ALL.len() - 1;
/// 字体预览示例行。
const FONT_PREVIEW: usize = LAST_FONT_COMBO + 1;
const MODULE_NAMES: [&str; Module::ALL.len()] =
    ["电台与播客", "音乐歌词", "NPC 对白", "警频播报", "警情卡"];
/// 已用 AddFontResourceExW 临时注册的随包字体家族。
static BUNDLED_FONTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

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
    browse_layout: HWND,
    resource_dir: HWND,
    layout_hint: HWND,
    settings_hotkey: HWND,
    toggle_hotkey: HWND,
    npc_mode: NpcMode,
    /// 补全模式的额外首句探测（实验开关）。切到 precision 时这个值原样留着，
    /// 切回补全还能继续用，不会因为保存而被静默重置。
    npc_completion_startup: bool,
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
        form.group([20, 54, 521, 142], "字幕显示与语言")?;
        form.group([20, 208, 521, 146], "资源与布局")?;
        form.group([20, 368, 521, 82], "全局快捷键")?;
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
            [34, settings_layout::combo_label_y(136), 113, 22],
            "数据库语言",
        )?;
        let language = form.combo(
            [163, 136, 362, 100],
            &["简体中文", "繁體中文"],
            usize::from(settings.language == "zh-Hant"),
        )?;
        form.hint(
            [34, 170, 490, 22],
            "显示方式作用于对白与歌词；各区域字号在「配色与字号」页单独设置。",
        )?;

        form.label(
            [34, settings_layout::field_label_y(233), 113, 22],
            "资源目录",
        )?;
        let resource_dir = form.edit(
            [163, 233, 271, 24],
            &settings.resource_dir.to_string_lossy(),
        )?;
        form.button([445, 232, 81, 26], BROWSE_RESOURCES, "浏览…")?;
        let use_layout = form.checkbox(
            [34, 260, 490, 22],
            USE_LAYOUT,
            "使用导入的界面布局",
            settings.use_custom_layout,
        )?;
        let layout_text = settings
            .hud_layout_file
            .as_deref()
            .map(|path| path.to_string_lossy())
            .unwrap_or_default();
        let layout_file = form.edit([34, 283, 400, 24], &layout_text)?;
        set_cue(layout_file, "自动查找布局文件");
        let browse_layout = form.button([445, 282, 81, 26], BROWSE_LAYOUT, "选择文件…")?;
        let layout_hint = form.hint([34, 312, 487, 28], "")?;

        form.label(
            [34, settings_layout::field_label_y(388), 122, 22],
            "打开设置",
        )?;
        let settings_hotkey = form.hotkey([163, 388, 134, 24], settings.settings_hotkey)?;
        form.label(
            [319, settings_layout::field_label_y(388), 75, 22],
            "切换字幕",
        )?;
        let toggle_hotkey = form.hotkey([400, 388, 126, 24], settings.toggle_hotkey)?;
        form.hint(
            [34, 420, 490, 22],
            "点击输入框后按组合键。按退格键、删除键或 Esc 键可清空。",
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
            browse_layout,
            resource_dir,
            layout_hint,
            settings_hotkey,
            toggle_hotkey,
            npc_mode: settings.npc_mode,
            npc_completion_startup: settings.npc_completion_startup,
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
        npc_completion_startup: bool,
        subtitle_styles: SubtitleStyles,
    ) -> Result<Settings> {
        let mut settings = self.layout_settings();
        settings.show_subtitles = checked(self.show_subtitles);
        settings.channels = channels;
        settings.channel_hotkeys = Some(channel_hotkeys);
        settings.steady_lyrics = steady_lyrics;
        settings.media_stereo_filter = media_stereo_filter;
        settings.npc_mode = npc_mode;
        // 补全模式的额外首句探测是实验开关：模式切到 precision 时这个值
        // 照样保存下来（只是对 precision 没有作用），切回补全还能继续用。
        settings.npc_completion_startup = npc_completion_startup;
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
            HudLayout::read(&path)?.ok_or("选中的界面布局文件已不存在。")?;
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
        // 没勾「使用导入的 HUD 布局」时，路径输入框和选择按钮一起灰显。
        let enabled = settings.use_custom_layout;
        for control in [self.layout_file, self.browse_layout] {
            unsafe { EnableWindow(control, i32::from(enabled)) };
        }
        if settings.use_custom_layout {
            match settings.load_hud_layout(directory) {
                Ok(Some(_)) => set_text(
                    self.layout_hint,
                    "已导入界面布局。拖过的位置、缩放和换行宽度优先于布局文件。",
                ),
                Ok(None) => set_text(self.layout_hint, "未找到界面布局文件，使用预设字号和位置。"),
                Err(_) => set_text(
                    self.layout_hint,
                    "布局文件无法读取。请选择有效的界面布局文件，或关闭「使用导入的界面布局」。",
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
            npc_completion_startup: self.npc_completion_startup,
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

    /// 记住补全模式的额外首句探测开关。
    pub fn remember_npc_completion_startup(&mut self, enabled: bool) {
        self.npc_completion_startup = enabled;
    }

    pub fn display_mode(&self) -> Display {
        match current(self.display) {
            1 => Display::Source,
            2 => Display::Bilingual,
            _ => Display::Translation,
        }
    }
}

const CHANNEL_NAMES: [&str; 4] = ["电台与播客", "音乐歌词", "NPC 对白", "警频播报"];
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
        (RECOMMENDED_FONT_FAMILY, "SourceHanSansSC-Regular.otf"),
        (RECOMMENDED_LATIN_FONT_FAMILY, "RobotoCondensed-Regular.ttf"),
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

/// 随包字体没有装进系统：用 FR_PRIVATE 临时注册，GDI 才能在下拉列表和预览里画出来。
fn register_bundled_fonts(directory: &Path) {
    for (family, file) in [
        (RECOMMENDED_FONT_FAMILY, "SourceHanSansSC-Regular.otf"),
        (RECOMMENDED_LATIN_FONT_FAMILY, "RobotoCondensed-Regular.ttf"),
    ] {
        let path = directory.join("HearClear-fonts").join(file);
        if !path.is_file() {
            continue;
        }
        let wide_path = wide(&path.to_string_lossy());
        let added = unsafe { AddFontResourceExW(wide_path.as_ptr(), FR_PRIVATE, std::ptr::null()) };
        if added > 0 {
            if let Ok(mut loaded) = BUNDLED_FONTS.lock() {
                if !loaded.iter().any(|name| name == family) {
                    loaded.push(family.to_owned());
                }
            }
        }
    }
}

/// 预览某个字体时实际拿去画字的字体名。「自动（中英分开）」没有单一字体名：
/// 有随包思源黑体就用它，否则退回系统雅黑。
fn preview_face(family: Option<&str>) -> String {
    match family {
        Some(name) if !name.is_empty() && name != AUTO_FONT_FAMILY && name != "默认字体" => {
            name.to_owned()
        }
        _ => {
            let bundled = BUNDLED_FONTS.lock().map_or(false, |fonts| {
                fonts.iter().any(|name| name == RECOMMENDED_FONT_FAMILY)
            });
            if bundled {
                RECOMMENDED_FONT_FAMILY.to_owned()
            } else {
                DEFAULT_FONT_FAMILY.to_owned()
            }
        }
    }
}

fn font_family_name(text: &str) -> Option<&str> {
    let name = text.trim();
    if name.is_empty() || name == AUTO_FONT_FAMILY || name == "默认字体" {
        None
    } else {
        Some(name)
    }
}

fn combo_item_text(control: HWND, index: i32) -> String {
    if index < 0 {
        return String::new();
    }
    let length = unsafe { SendMessageW(control, CB_GETLBTEXTLEN, index as usize, 0) };
    if length < 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    unsafe {
        SendMessageW(
            control,
            CB_GETLBTEXT,
            index as usize,
            buffer.as_mut_ptr() as isize,
        )
    };
    let end = buffer
        .iter()
        .position(|&code| code == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn combo_text(control: HWND) -> String {
    let index = current(control);
    if index >= 0 {
        combo_item_text(control, index as i32)
    } else {
        entered(control)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(super) struct StylesPage {
    controls: Vec<HWND>,
    original: SubtitleStyles,
    displays: [HWND; 4],
    offsets: [HWND; 4],
    fonts: [HWND; Module::ALL.len()],
    spacing: [HWND; Module::ALL.len()],
    lyrics_mode: HWND,
    /// 聊天式字幕历史在停顿后的处理：停顿后清除（默认）/ 保留。
    caption_history: HWND,
    /// 歌词两侧的音符字符（单个字符，留空为 ♪）。
    lyrics_note: HWND,
    /// 字体示例行：用当前那一行的字体画「中文示例 Abc 123」。
    preview_label: HWND,
    preview_row: Cell<usize>,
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
        form.group([20, 358, 521, 82], "歌词与字幕历史")?;
        form.label([34, 78, 86, 22], "区域")?;
        form.label([126, 78, 136, 22], "字体")?;
        form.label([268, 78, 52, 22], "字间距")?;
        form.label([326, 78, 110, 22], "显示语言")?;
        form.label([448, 78, 78, 22], "同步（毫秒）")?;

        let mut fonts = [0; Module::ALL.len()];
        let mut spacing = [0; Module::ALL.len()];
        register_bundled_fonts(directory);
        let installed = installed_fonts(parent, directory);
        let font_names: Vec<_> = installed.iter().map(String::as_str).collect();
        let mut displays = [0; 4];
        let mut offsets = [0; 4];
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
                MODULE_NAMES[i],
            )?;
            fonts[i] = form.font_combo(
                [126, y, 136, 235],
                style.font_family.as_deref(),
                &font_names,
                FIRST_FONT_COMBO + i,
            )?;
            spacing[i] = form.edit([268, y, 52, 24], &style.letter_spacing.to_string())?;
            if let Some(&channel) = Channel::ALL.get(i) {
                let style = styles.channel(channel);
                displays[i] = form.combo(
                    [326, y, 116, 130],
                    &[
                        global_display_label(settings.display),
                        "中文优先",
                        "仅显示原文",
                        "中英双语",
                    ],
                    style.display.map_or(0, |v| display_index(v) + 1),
                )?;
                offsets[i] = form.edit([448, y, 78, 24], &style.offset_ms.to_string())?;
            }
        }
        form.hint(
            [34, 272, 493, 20],
            "自动＝中英文各取一款内置字体。字间距 −2 至 12 像素。",
        )?;
        form.hint(
            [34, 296, 493, 20],
            "字幕同步范围 −5000 至 5000 毫秒（留空为 0）。正数提前，负数延后。",
        )?;
        let preview_label = form.owner_static([34, 320, 493, 24])?;

        form.label(
            [
                34,
                settings_layout::combo_label_y(384),
                92,
                settings_layout::LABEL_HEIGHT,
            ],
            "歌词样式",
        )?;
        let lyrics_mode = form.combo(
            [126, 384, 160, 96],
            &["QQ 式滚动歌词", "单行歌词"],
            usize::from(styles.lyrics_mode(layout.as_ref()) == LyricsMode::SingleLine),
        )?;
        // 字幕历史与歌词样式同一行排布：右半边留给「停顿后清除 / 保留」下拉框，
        // 不新增行高，避免挤压页面底部状态行。
        form.label(
            [
                302,
                settings_layout::combo_label_y(384),
                70,
                settings_layout::LABEL_HEIGHT,
            ],
            "字幕历史",
        )?;
        let caption_history = form.combo(
            [376, 384, 150, 96],
            &["停顿后清除", "停顿后保留"],
            usize::from(styles.caption_history == CaptionHistory::Keep),
        )?;
        form.label(
            [
                34,
                settings_layout::field_label_y(416),
                92,
                settings_layout::LABEL_HEIGHT,
            ],
            "歌词音符",
        )?;
        let lyrics_note = form.edit(
            [126, 416, 92, 24],
            styles.blocks.lyrics.music_note.as_deref().unwrap_or(""),
        )?;
        set_cue(lyrics_note, "♪");
        form.hint([228, 417, 308, 22], "单个字符，留空使用默认 ♪（U+266A）")?;
        Ok(Self {
            controls: form.controls,
            original: styles.clone(),
            displays,
            offsets,
            fonts,
            spacing,
            lyrics_mode,
            caption_history,
            lyrics_note,
            preview_label,
            preview_row: Cell::new(0),
        })
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    /// 用户选了或点了哪一行的字体：把预览切到那一行并重画。
    pub fn focus_font(&self, id: usize) {
        let row = id.saturating_sub(FIRST_FONT_COMBO);
        if row < self.fonts.len() && self.preview_row.get() != row {
            self.preview_row.set(row);
            self.repaint();
        }
    }

    pub fn repaint(&self) {
        unsafe { InvalidateRect(self.preview_label, std::ptr::null(), 0) };
    }

    /// 字体下拉列表和预览行的自绘。
    pub fn draw_item(&self, item: &DRAWITEMSTRUCT) -> bool {
        match item.CtlType {
            ODT_STATIC => {
                if item.hwndItem != self.preview_label {
                    return false;
                }
                self.paint_preview(item);
                true
            }
            ODT_COMBOBOX => {
                if !self.fonts.contains(&item.hwndItem) {
                    return false;
                }
                self.paint_font_item(item);
                true
            }
            _ => false,
        }
    }

    fn preview_family(&self) -> Option<String> {
        let row = self.preview_row.get().min(self.fonts.len() - 1);
        let text = combo_text(self.fonts[row]);
        font_family_name(&text).map(str::to_owned)
    }

    fn paint_preview(&self, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let rc = item.rcItem;
        let row = self.preview_row.get().min(MODULE_NAMES.len() - 1);
        unsafe {
            let brush = CreateSolidBrush(theme::page());
            FillRect(dc, &rc, brush);
            DeleteObject(brush);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, theme::ink());
            let prefix = wide(&format!("字体预览（{}）：", MODULE_NAMES[row]));
            let ui_font = SelectObject(dc, ui::font());
            let mut measured = rc;
            DrawTextW(
                dc,
                prefix.as_ptr(),
                -1,
                &mut measured,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX,
            );
            let mut prefix_rect = RECT {
                left: rc.left,
                top: rc.top,
                right: measured.right,
                bottom: rc.bottom,
            };
            DrawTextW(
                dc,
                prefix.as_ptr(),
                -1,
                &mut prefix_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let family = self.preview_family();
            let face = preview_face(family.as_deref());
            let sample_font = ui::named_font(&face, -ui::scale(16));
            SelectObject(dc, sample_font);
            let sample = wide("中文示例 Abc 123");
            let mut sample_rect = RECT {
                left: measured.right + ui::scale(4),
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            DrawTextW(
                dc,
                sample.as_ptr(),
                -1,
                &mut sample_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(dc, ui_font);
        }
    }

    fn paint_font_item(&self, item: &DRAWITEMSTRUCT) {
        let closed = item.itemID == u32::MAX || item.itemState & ODS_COMBOBOXEDIT != 0;
        let index = if closed {
            current(item.hwndItem) as i32
        } else {
            item.itemID as i32
        };
        let text = combo_item_text(item.hwndItem, index);
        let highlighted = !closed && item.itemState & ODS_SELECTED != 0;
        let (background, foreground) = if highlighted {
            theme::selection()
        } else {
            (theme::field(), theme::ink())
        };
        unsafe {
            let dc = item.hDC;
            let brush = CreateSolidBrush(background);
            FillRect(dc, &item.rcItem, brush);
            DeleteObject(brush);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, foreground);
            let face = preview_face(font_family_name(&text));
            let font = ui::named_font(&face, -ui::scale(15));
            let old = SelectObject(dc, font);
            let line = wide(&text);
            let mut rect = item.rcItem;
            rect.left += ui::scale(4);
            rect.right -= ui::scale(4);
            DrawTextW(
                dc,
                line.as_ptr(),
                -1,
                &mut rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(dc, old);
        }
    }

    pub fn preview_values(&self) -> SubtitleStyles {
        let mut styles = self.original.clone();
        styles.lyrics_mode = Some(if current(self.lyrics_mode) == 1 {
            LyricsMode::SingleLine
        } else {
            LyricsMode::Scroll
        });
        styles.caption_history = if current(self.caption_history) == 1 {
            CaptionHistory::Keep
        } else {
            CaptionHistory::Clear
        };
        for (i, module) in Module::ALL.into_iter().enumerate() {
            let block = styles.blocks.get_mut(module);
            let name = combo_text(self.fonts[i]);
            let name = name.trim();
            block.font_family = font_family_name(name).map(Into::into);
            if let Ok(value) = parse_spacing(&entered(self.spacing[i])) {
                block.letter_spacing = value;
            }
        }
        let note = entered(self.lyrics_note);
        let note = note.trim();
        if note.is_empty() {
            styles.blocks.lyrics.music_note = None;
        } else if let Some(note) = parse_music_note(note) {
            styles.blocks.lyrics.music_note = Some(note.to_string());
        }
        styles
    }

    pub fn values(&self) -> Result<SubtitleStyles> {
        let styles = self.preview_values();
        for control in self.spacing {
            parse_spacing(&entered(control))?;
        }
        let note = entered(self.lyrics_note);
        let note = note.trim();
        if !note.is_empty() && parse_music_note(note).is_none() {
            return Err("歌词音符请填单个字符（例如 ♪ ♫ ♩ ♬ 🎵），留空使用默认 ♪。".into());
        }
        let mut blocks = [styles.radio, styles.music, styles.npc, styles.police];
        for (i, style) in blocks.iter_mut().enumerate() {
            style.display = match current(self.displays[i]) {
                1 => Some(Display::Translation),
                2 => Some(Display::Source),
                3 => Some(Display::Bilingual),
                _ => None,
            };
            let raw_offset = entered(self.offsets[i]);
            let raw_offset = raw_offset.trim();
            // 和字间距一样：清空就是 0，不把空格子当成填错。
            style.offset_ms = if raw_offset.is_empty() {
                0
            } else {
                raw_offset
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
                    })?
            };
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
    }

    pub fn remember_saved_values(&mut self, styles: &SubtitleStyles) {
        self.original.clone_from(styles);
    }
}

pub(super) struct PolicePage {
    controls: Vec<HWND>,
    display: HWND,
    card_style: HWND,
    feed: HWND,
    recent_lines: HWND,
    card_width: HWND,
    /// 切到动态状态卡前，原版「显示条数」下拉框的选择。
    feed_backup: Cell<usize>,
    /// 切到动态状态卡前，原版「多条最多保留」输入框的内容。
    lines_backup: RefCell<String>,
    /// 当前是否正在显示动态状态卡固定三行的只读视图。
    upstream_view: Cell<bool>,
}

impl PolicePage {
    pub fn create(parent: HWND, module: HINSTANCE, styles: &SubtitleStyles) -> Result<Self> {
        let mut form = Form {
            parent,
            module,
            controls: Vec::new(),
        };
        form.group([20, 54, 521, 118], "显示内容")?;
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
        form.label(
            [34, settings_layout::combo_label_y(124), 122, 22],
            "警情与警频外观",
        )?;
        let card_style = form.combo_with_id(
            [163, 124, 362, 100],
            &["常驻文字卡（静态）", "动态状态卡"],
            usize::from(styles.police_card_style == PoliceCardStyle::Upstream),
            POLICE_CARD_STYLE_COMBO,
        )?;

        form.group([20, 186, 521, 136], "警频对话")?;
        form.label(
            [34, settings_layout::combo_label_y(218), 122, 22],
            "显示条数",
        )?;
        let feed = form.combo(
            [163, 218, 362, 100],
            &["单条（最新通报）", "多条（从底部滑入）"],
            usize::from(styles.police_feed == PoliceFeedMode::Recent),
        )?;
        form.label(
            [34, settings_layout::field_label_y(256), 122, 22],
            "多条最多保留",
        )?;
        let recent_lines = form.edit(
            [163, 256, 66, 24],
            &styles.recent_police_lines().to_string(),
        )?;
        form.label(
            [244, settings_layout::field_label_y(256), 250, 22],
            "条（1–10）",
        )?;
        form.hint(
            [34, 289, 493, 22],
            "静态常驻卡下警频可选 1–10 条；动态状态卡固定 3 行，不可修改。",
        )?;

        form.group([20, 337, 521, 92], "警情卡")?;
        form.label(
            [34, settings_layout::field_label_y(369), 122, 22],
            "卡片宽度",
        )?;
        let card_width = form.edit([163, 369, 66, 24], &styles.police_card_width().to_string())?;
        form.label(
            [244, settings_layout::field_label_y(369), 250, 22],
            "像素（260–420）",
        )?;
        // 说明只占一行，底边 425 留在「警情卡」分组内；底部状态行在 456，
        // 不再和它重叠。寿命覆盖只保留在配置里，界面不再展示难懂的 .json 文件名输入。
        form.hint(
            [34, 403, 493, 22],
            "整套切换：动态状态卡同时启用动态警情卡与警频（固定三行）；卡片宽度只作用于静态常驻文字卡。",
        )?;
        let page = Self {
            controls: form.controls,
            display,
            card_style,
            feed,
            recent_lines,
            card_width,
            feed_backup: Cell::new(usize::from(styles.police_feed == PoliceFeedMode::Recent)),
            lines_backup: RefCell::new(styles.recent_police_lines().to_string()),
            upstream_view: Cell::new(false),
        };
        page.sync_style();
        Ok(page)
    }

    /// 动态状态卡外观的警频固定三行、不可修改；「显示条数」「多条最多保留」
    /// 只作用于常驻文字卡。切到动态状态卡时灰显控件并显示固定值 3，切回恢复原值。
    pub fn sync_style(&self) {
        let style = if current(self.card_style) == 1 {
            PoliceCardStyle::Upstream
        } else {
            PoliceCardStyle::Persistent
        };
        let enabled = style.uses_feed_line_settings();
        if enabled {
            if self.upstream_view.replace(false) {
                unsafe {
                    SendMessageW(self.feed, CB_SETCURSEL, self.feed_backup.get(), 0);
                }
                set_text(self.recent_lines, &self.lines_backup.borrow());
            }
        } else {
            if !self.upstream_view.replace(true) {
                self.feed_backup.set(current(self.feed).max(0) as usize);
                *self.lines_backup.borrow_mut() = entered(self.recent_lines);
            }
            // 动态状态卡的多句同屏由算法驱动，固定最多三行；显示成不能改的 3。
            unsafe {
                SendMessageW(self.feed, CB_SETCURSEL, 1, 0);
            }
            set_text(self.recent_lines, &MAX_UPSTREAM_CAPTION_LINES.to_string());
        }
        for control in [self.feed, self.recent_lines, self.card_width] {
            unsafe { EnableWindow(control, i32::from(enabled)) };
        }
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
        let upstream = current(self.card_style) == 1;
        // 动态状态卡不使用原版「多条最多保留」：控件已停用，保存时
        // 原样保留旧值，也不因停用控件里的残留文本挡住保存。
        let recent_lines = if upstream {
            styles.police_recent_lines
        } else {
            number(
                self.recent_lines,
                MIN_POLICE_RECENT_LINES..=MAX_POLICE_RECENT_LINES,
                DEFAULT_POLICE_RECENT_LINES,
                "警频多条模式请输入 1 到 10 条。",
            )?
        };
        styles.police_recent_lines = recent_lines;
        // 动态状态卡的宽度由内容决定，卡片宽度控件已停用，保存时保留旧值，
        // 也不因停用控件里的残留文本挡住保存。
        if !upstream {
            let text = entered(self.card_width);
            let card_width = if text.trim().is_empty() {
                DEFAULT_POLICE_CARD_WIDTH
            } else {
                text.trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|value| POLICE_CARD_WIDTH_RANGE.contains(value))
                    .ok_or("警情卡宽度请输入 260 到 420 之间的像素数。")?
            };
            styles.police_card_width =
                (card_width != DEFAULT_POLICE_CARD_WIDTH).then_some(card_width);
        }
        // `police_lifecycle` 只保留在配置里（`police_lifecycle.json` 仍生效），
        // 界面上不再提供输入框，保存时原样保留旧值。
        // 动态状态卡视图里下拉框显示的是固定值，不代表用户选择，保存时保留原值。
        if !upstream {
            styles.police_feed = if current(self.feed) == 1 {
                PoliceFeedMode::Recent
            } else {
                PoliceFeedMode::Latest
            };
        }
        styles.police_display = match current(self.display) {
            0 => PoliceDisplay::RadioOnly,
            2 => PoliceDisplay::CardOnly,
            _ => PoliceDisplay::RadioAndCard,
        };
        styles.police_card_style = if upstream {
            PoliceCardStyle::Upstream
        } else {
            PoliceCardStyle::Persistent
        };
        Ok(())
    }

    pub fn fill_defaults(&self, styles: &SubtitleStyles) {
        self.upstream_view.set(false);
        self.feed_backup
            .set(usize::from(styles.police_feed == PoliceFeedMode::Recent));
        *self.lines_backup.borrow_mut() = styles.recent_police_lines().to_string();
        unsafe {
            SendMessageW(
                self.card_style,
                CB_SETCURSEL,
                usize::from(styles.police_card_style == PoliceCardStyle::Upstream),
                0,
            );
            SendMessageW(self.feed, CB_SETCURSEL, self.feed_backup.get(), 0);
        }
        set_text(self.recent_lines, &styles.recent_police_lines().to_string());
        set_text(self.card_width, &styles.police_card_width().to_string());
        self.sync_style();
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
    swatches: [[HWND; 2]; Module::ALL.len()],
    secondary: [HWND; 2],
    /// 警情卡标题字号（留空＝按正文字号自动排版）。
    heading: HWND,
    /// 「放不下时自动缩字」——作用于全部五个区域。
    fit: HWND,
    /// 打开页面时复选框的初始状态；保存时只有它真的被改动过才写回全部区域，
    /// 免得五个区域原本不一致时被一次保存悄悄统一。
    fit_initial: Cell<bool>,
    /// 当前是否动态状态卡外观；该外观的默认色与默认字号按新版取值。
    upstream: Cell<bool>,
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
        // 列宽先算好：六个输入框加两个色块，从 34 排到 482；段名组与正文组
        // 之间留 8 px 空档，视觉上就是两栏，不用画分隔线。
        const COLUMNS: [[i32; 2]; 6] = [
            [106, 62],
            [198, 44],
            [246, 44],
            [298, 62],
            [390, 44],
            [438, 44],
        ];
        const PICKERS: [i32; 2] = [170, 362];
        const SWATCH: [i32; 2] = [24, 24];
        // 表头只在页顶出现一次，两节共用：省掉重复两遍的「颜色 / 不透明度 / 字号」。
        form.label([34, 54, 68, 20], "区域")?;
        form.label([106, 54, 184, 20], "段名／标题／标签")?;
        form.label([298, 54, 184, 20], "正文")?;
        // 每个小表头以它负责的输入框/色块为中心对齐（色块归在「颜色」下面）。
        for (x, title) in [
            (122, "颜色"),
            (192, "不透明度"),
            (240, "字号"),
            (314, "颜色"),
            (384, "不透明度"),
            (432, "字号"),
        ] {
            form.label([x, 72, 56, 18], title)?;
        }
        form.group([20, 96, 521, 18], "字幕区域（对白与歌词）")?;
        let mut rows = [[0; 6]; Module::ALL.len()];
        let mut swatches = [[0; 2]; Module::ALL.len()];
        for (i, row) in rows.iter_mut().take(3).enumerate() {
            let y = 116 + i as i32 * 29;
            form.label(
                [
                    34,
                    settings_layout::field_label_y(y),
                    68,
                    settings_layout::LABEL_HEIGHT,
                ],
                ["电台", "音乐", "NPC 对白"][i],
            )?;
            for (field, [x, width]) in row.iter_mut().zip(COLUMNS) {
                *field = form.edit([x, y, width, 24], "")?;
            }
            swatches[i][0] = form.swatch(
                [PICKERS[0], y, SWATCH[0], SWATCH[1]],
                FIRST_COLOR_PICKER + i * 2,
            )?;
            swatches[i][1] = form.swatch(
                [PICKERS[1], y, SWATCH[0], SWATCH[1]],
                FIRST_COLOR_PICKER + i * 2 + 1,
            )?;
            hint_appearance_row(row);
        }
        form.group([20, 208, 521, 18], "警频与警情卡")?;
        // 警频播报：段名/正文六格 + 小字字号一号。
        let mut secondary = [0; 2];
        for (offset, area) in [3usize, 4].into_iter().enumerate() {
            let y = 228 + offset as i32 * 54;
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
            swatches[area][0] = form.swatch(
                [PICKERS[0], y, SWATCH[0], SWATCH[1]],
                FIRST_COLOR_PICKER + area * 2,
            )?;
            swatches[area][1] = form.swatch(
                [PICKERS[1], y, SWATCH[0], SWATCH[1]],
                FIRST_COLOR_PICKER + area * 2 + 1,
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
                ["警频小字字号", "警情小字字号"][offset],
            )?;
            secondary[offset] = form.edit([246, under, 44, 24], "")?;
            set_cue(secondary[offset], "像素");
        }
        let card_under = 228 + 54 + 26;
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
        set_cue(heading, "像素");
        form.group([20, 342, 521, 18], "排版")?;
        let fit = form.checkbox(
            [34, 362, 493, 24],
            FIT_TEXT,
            "放不下时自动缩字（关掉＝严格按字号，多了换行或分页）",
            false,
        )?;
        // 说明放在最下面，三行，整行宽；比底部状态行高 12 px。
        form.hint(
            [34, 392, 493, 72],
            "「段名」＝标题／标签与图标；「正文」＝字幕／数值／描述。点色块或输入 6 位颜色代码（如 #FF8800）；字号以 1080 分辨率画面为准。\r\n\
默认字号：警情卡 标题 20、段名 17、正文 18、小字 15；警频 24/24/19。标题留空＝按正文自动。\r\n\
小字用于警情标签与徽标、警频原文行；灰字＝默认值，清空＝跟默认走。",
        )?;

        let mut page = Self {
            controls: form.controls,
            rows,
            swatches,
            secondary,
            heading,
            fit,
            fit_initial: Cell::new(false),
            upstream: Cell::new(false),
        };
        let layout = settings
            .use_custom_layout
            .then(|| settings.load_hud_layout(directory).ok().flatten())
            .flatten();
        page.fill(settings, layout.as_ref());
        Ok(page)
    }

    /// 把配置写进输入框：填过的显示数字，没填的留空、把「不填会是多少」写进
    /// 灰字提示。留空才代表「跟默认走」，所以改过别的区域再切回这一页，用户
    /// 敲进去的数字不会被派生值改写。
    pub fn fill(&mut self, settings: &Settings, layout: Option<&HudLayout>) {
        let upstream = settings.subtitle_styles.police_card_style == PoliceCardStyle::Upstream;
        self.upstream.set(upstream);
        for (i, area) in Module::ALL.into_iter().enumerate() {
            let block = settings.subtitle_styles.blocks.get(area);
            let panel = HudPanel::place(area, [1920, 1080], settings, layout);
            let [[pr, pg, pb], [br, bg, bb]] = area.default_inks_for(upstream);
            let values = [
                block.paint.prefix.color.map(format_color),
                Some(block.paint.prefix.opacity.to_string()),
                block.paint.prefix_size.map(|size| size.to_string()),
                block.paint.body.color.map(format_color),
                Some(block.paint.body.opacity.to_string()),
                block.text_size.map(|size| size.to_string()),
            ];
            let defaults = [
                format_color([pr, pg, pb]),
                "0–100".into(),
                panel.prefix_size.to_string(),
                format_color([br, bg, bb]),
                "0–100".into(),
                panel.font_size.to_string(),
            ];
            for ((control, value), default) in self.rows[i].into_iter().zip(values).zip(defaults) {
                set_text(control, value.as_deref().unwrap_or_default());
                set_cue(control, &default);
            }
            if let Some(index) = [Module::PoliceRadio, Module::PoliceStatus]
                .iter()
                .position(|&module| module == area)
            {
                let size = block.secondary_text_size;
                set_text(
                    self.secondary[index],
                    &size.map(|size| size.to_string()).unwrap_or_default(),
                );
                set_cue(self.secondary[index], &panel.secondary_size.to_string());
            }
            if area == Module::PoliceStatus {
                let size = block.heading_text_size;
                set_text(
                    self.heading,
                    &size.map(|size| size.to_string()).unwrap_or_default(),
                );
                set_cue(self.heading, &panel.heading_size.to_string());
            }
        }
        // 任一区域开着就显示为勾选；记下这个初始状态，保存时没动过它就不写回，
        // 五个区域原本不一致时不会被一次保存悄悄统一。
        let fit = Module::ALL
            .iter()
            .any(|area| settings.subtitle_styles.blocks.get(*area).fit_text());
        self.fit_initial.set(fit);
        set_checked(self.fit, fit);
        self.repaint();
    }

    pub fn show(&self, show: bool) {
        for &control in &self.controls {
            unsafe { ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn repaint(&self) {
        for swatch in self.swatches.iter().flatten() {
            unsafe { InvalidateRect(*swatch, std::ptr::null(), 0) };
        }
    }

    /// 某个颜色或透明度输入框改了：重画同一格的色块，更新即时预览。
    pub fn input_changed(&self, control: HWND) -> bool {
        for (area, row) in self.rows.iter().enumerate() {
            for side in 0..2 {
                if control == row[side * 3] || control == row[side * 3 + 1] {
                    unsafe { InvalidateRect(self.swatches[area][side], std::ptr::null(), 0) };
                    return true;
                }
            }
        }
        false
    }

    /// 色块自绘：外圈是细边框（输入的色值不合法时变红），里面填按不透明度
    /// 叠在页面底色上的颜色，也就是实际看起来的颜色。
    pub fn draw_item(&self, item: &DRAWITEMSTRUCT) -> bool {
        if item.CtlType != ODT_BUTTON {
            return false;
        }
        let id = item.CtlID as usize;
        if !(FIRST_COLOR_PICKER..=LAST_COLOR_PICKER).contains(&id)
            || !self
                .swatches
                .iter()
                .flatten()
                .any(|&handle| handle == item.hwndItem)
        {
            return false;
        }
        let index = id - FIRST_COLOR_PICKER;
        let (color, valid) = self.swatch_effective(index);
        let border = if valid {
            theme::track()
        } else {
            theme::warning()
        };
        let inset = ui::scale(2).max(1);
        let width = ui::scale(1).max(1);
        let rc = item.rcItem;
        let outer = RECT {
            left: rc.left + inset,
            top: rc.top + inset,
            right: rc.right - inset,
            bottom: rc.bottom - inset,
        };
        let inner = RECT {
            left: outer.left + width,
            top: outer.top + width,
            right: outer.right - width,
            bottom: outer.bottom - width,
        };
        unsafe {
            let dc = item.hDC;
            let page_brush = CreateSolidBrush(theme::page());
            FillRect(dc, &rc, page_brush);
            DeleteObject(page_brush);
            let border_brush = CreateSolidBrush(border);
            FillRect(dc, &outer, border_brush);
            DeleteObject(border_brush);
            let fill =
                u32::from(color[0]) | (u32::from(color[1]) << 8) | (u32::from(color[2]) << 16);
            let color_brush = CreateSolidBrush(fill);
            FillRect(dc, &inner, color_brush);
            DeleteObject(color_brush);
            if GetFocus() == item.hwndItem {
                DrawFocusRect(dc, &rc);
            }
        }
        true
    }

    fn swatch_effective(&self, index: usize) -> ([u8; 3], bool) {
        let area = index / 2;
        let side = index % 2;
        let row = &self.rows[area];
        let [prefix, body] = Module::ALL[area].default_inks_for(self.upstream.get());
        let default = if side == 0 { prefix } else { body };
        let (base, valid) = match parse_color(&entered(row[side * 3])) {
            Ok(Some(color)) => (color, true),
            Ok(None) => (default, true),
            Err(_) => (default, false),
        };
        let opacity = entered(row[side * 3 + 1])
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 100)
            .unwrap_or(100);
        (blend_color(base, theme::page_rgb(), opacity), valid)
    }

    pub fn choose_color(&self, owner: HWND, id: usize) {
        let index = id - FIRST_COLOR_PICKER;
        let control = self.rows[index / 2][(index % 2) * 3];
        let [prefix, body] = Module::ALL[index / 2].default_inks_for(self.upstream.get());
        let default: [u8; 3] = if index % 2 == 0 { prefix } else { body };
        let [r, g, b] = parse_color(&entered(control))
            .ok()
            .flatten()
            .unwrap_or(default);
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
            set_text(control, &format_color([r, g, b]));
            unsafe { InvalidateRect(self.swatches[index / 2][index % 2], std::ptr::null(), 0) };
        }
    }

    pub fn apply(&self, styles: &mut SubtitleStyles) -> Result<()> {
        let mut blocks = styles.blocks.clone();
        let mut legacy_lyrics = styles.lyrics_size;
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
                prefix_size: parse_size(&prefix_size, MIN_RENDERED_FONT_SIZE, MAX_FONT_SIZE)?,
            };
            let previous_text_size = style.text_size;
            style.text_size = parse_size(&body_size, MIN_RENDERED_FONT_SIZE, MAX_FONT_SIZE)?;
            if let Some(index) = [Module::PoliceRadio, Module::PoliceStatus]
                .iter()
                .position(|&module| module == area)
            {
                style.secondary_text_size = parse_size(
                    &entered(self.secondary[index]),
                    MIN_RENDERED_FONT_SIZE,
                    MAX_FONT_SIZE,
                )?;
            }
            if area == Module::PoliceStatus {
                style.heading_text_size = parse_size(
                    &entered(self.heading),
                    MIN_RENDERED_FONT_SIZE,
                    MAX_FONT_SIZE,
                )?;
            }
            // 歌词字号原本优先取旧的 `lyrics_size`。只有这一页真的改了歌词的
            // 正文字号（填新值或清空回默认）才清掉旧字段，否则「恢复默认」对
            // 它不起作用；只是切到这一页或保存其它区域的改动时原样保留，
            // 不会把老配置里正在生效的歌词字号悄悄换掉。
            if area == Module::Lyrics && style.text_size != previous_text_size {
                legacy_lyrics = None;
            }
        }
        // 五个区域共用这一个开关。只有复选框相对打开页面时的初始状态真的变了，
        // 才把新值写到全部区域；没动过就保留每个区域各自原来的值。
        let fit = checked(self.fit);
        if fit != self.fit_initial.get() {
            for area in Module::ALL {
                blocks.get_mut(area).fit_text = Some(fit);
            }
        }
        styles.blocks = blocks;
        styles.lyrics_size = legacy_lyrics;
        Ok(())
    }
}

/// 把半透明的前景色叠到底色上，返回看起来的颜色。`opacity` 是 0–100。
fn blend_color(foreground: [u8; 3], background: [u8; 3], opacity: u8) -> [u8; 3] {
    let alpha = u32::from(opacity.min(100));
    let mix = |front: u8, back: u8| -> u8 {
        ((u32::from(front) * alpha + u32::from(back) * (100 - alpha) + 50) / 100) as u8
    };
    [
        mix(foreground[0], background[0]),
        mix(foreground[1], background[1]),
        mix(foreground[2], background[2]),
    ]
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
                0 => "#FF8800",
                1 => "0–100",
                _ => "像素",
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

/// 空＝不填，也就是「跟默认走」；填了就必须是范围内的整数。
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

    /// 说明文字：沿用标签控件，但文字颜色淡一档（`ui::mark_dim`）。
    fn hint(&mut self, bounds: [i32; 4], text: &str) -> Result<HWND> {
        let hwnd = self.label(bounds, text)?;
        ui::mark_dim(hwnd);
        Ok(hwnd)
    }

    /// 由父窗口自绘的静态控件。
    fn owner_static(&mut self, bounds: [i32; 4]) -> Result<HWND> {
        self.add(w!("STATIC"), SS_OWNERDRAW as u32, bounds, FONT_PREVIEW, "")
    }

    /// 颜色色块按钮：点它打开取色对话框，外观由 `AppearancePage::draw_item` 画。
    fn swatch(&mut self, bounds: [i32; 4], id: usize) -> Result<HWND> {
        self.add(
            w!("BUTTON"),
            WS_TABSTOP | BS_OWNERDRAW as u32,
            bounds,
            id,
            "",
        )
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
        id: usize,
    ) -> Result<HWND> {
        // 下拉列表自绘（`StylesPage::draw_item`）：列表里每个字体名用该字体
        // 本身画出来，收起时选中的字体名也用它自己的字形显示。
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP
                | WS_VSCROLL
                | (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32,
            bounds,
            id,
            "",
        )?;
        unsafe { SendMessageW(control, CB_SETDROPPEDWIDTH, ui::scale(260) as usize, 0) };
        Self::populate_combo(control, options, 0)?;
        let mut selected = 0;
        if let Some(family) = family {
            if let Some(index) = options.iter().position(|option| *option == family) {
                selected = index;
            } else if font_family_name(family).is_some() {
                // 配置里存的字体不在本机列表里（例如从装了别的字体的机器
                // 拷来的配置）：补一行，别在保存时把它悄悄丢掉。
                let text = wide(family);
                let index =
                    unsafe { SendMessageW(control, CB_ADDSTRING, 0, text.as_ptr() as isize) };
                if index >= 0 {
                    selected = index as usize;
                }
            }
        }
        unsafe { SendMessageW(control, CB_SETCURSEL, selected, 0) };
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

    fn combo_with_id(
        &mut self,
        bounds: [i32; 4],
        options: &[&str],
        selected: usize,
        id: usize,
    ) -> Result<HWND> {
        let control = self.add(
            w!("COMBOBOX"),
            WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            bounds,
            id,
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
        Display::Source => "全局·仅显示原文",
        Display::Bilingual => "全局·中英双语",
    }
}

pub(super) fn dropdown(
    parent: HWND,
    module: HINSTANCE,
    bounds: [i32; 4],
    options: &[&str],
    selected: usize,
    id: usize,
) -> Result<HWND> {
    let control = control(
        parent,
        module,
        w!("COMBOBOX"),
        WS_TABSTOP | CBS_DROPDOWNLIST as u32,
        bounds,
        id,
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
    if key == VK_TAB || down(VK_LWIN) || down(VK_RWIN) {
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
    // 正在录快捷键时 Esc 只清空输入框，不交给主循环关窗口（否则未保存的修改会丢）。
    if key == VK_ESCAPE {
        if modifiers == Modifiers::default() {
            set_text(message.hwnd, "");
        }
        return true;
    }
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
        lpstrFilter: w!("界面布局 (*.json)\0*.json\0"),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: w!("选择界面布局文件"),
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
        title: w!("选择存放字幕资源的文件夹"),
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
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    #[test]
    fn a_swatch_blends_the_colour_with_its_opacity() {
        assert_eq!(
            blend_color([200, 100, 50], [0x1b, 0x1a, 0x18], 100),
            [200, 100, 50]
        );
        assert_eq!(
            blend_color([0xff, 0xff, 0xff], [0x00, 0x00, 0x00], 0),
            [0, 0, 0]
        );
        assert_eq!(
            blend_color([0x64, 0x32, 0x00], [0x00, 0x00, 0x00], 50),
            [0x32, 0x19, 0x00]
        );
    }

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
            // 字体下拉框是自绘的下拉列表：默认的随包字体不在本机字体列表里时
            // 也要补进去并选中，保存后不能悄悄变成「自动」。
            assert_eq!(combo_text(styles.fonts[0]), RECOMMENDED_FONT_FAMILY);
            assert!(unsafe { SendMessageW(styles.fonts[0], CB_GETCOUNT, 0, 0) } >= 2);
            unsafe { SendMessageW(styles.fonts[1], CB_SETCURSEL, 0, 0) };
            assert_eq!(styles.values()?.blocks.lyrics.font_family, None);
            // 字幕历史默认「停顿后清除」，下拉框回显第一项。
            assert_eq!(current(styles.caption_history), 0);
            assert_eq!(combo_text(styles.caption_history), "停顿后清除");
            assert_eq!(styles.values()?.caption_history, CaptionHistory::Clear);
            let mut custom = initial.clone();
            custom.subtitle_styles.blocks.dialogue.font_family = Some("Unlisted Test Font".into());
            custom.subtitle_styles.blocks.lyrics.music_note = Some("🎵".into());
            custom.subtitle_styles.caption_history = CaptionHistory::Keep;
            let custom_page = StylesPage::create(parent, module, &custom, &directory)?;
            assert_eq!(combo_text(custom_page.fonts[0]), "Unlisted Test Font");
            assert_eq!(
                custom_page.values()?.blocks.dialogue.font_family.as_deref(),
                Some("Unlisted Test Font")
            );
            assert_eq!(entered(custom_page.lyrics_note), "🎵");
            assert_eq!(custom_page.values()?.blocks.lyrics.music_note(), '🎵');
            // 旧配置里的「保留」要能在界面上回显为第二项，保存时原样带回。
            assert_eq!(current(custom_page.caption_history), 1);
            assert_eq!(combo_text(custom_page.caption_history), "停顿后保留");
            assert_eq!(custom_page.values()?.caption_history, CaptionHistory::Keep);
            let police = PolicePage::create(parent, module, &initial.subtitle_styles)?;
            let mut police_styles = styles.values()?;
            // 旧配置里的翻页时长已经不在界面上：保存时原样带回去，不能被清掉。
            police_styles.police_idle_seconds = Some(35);
            // 寿命覆盖只保留在配置里（没有输入框）：保存时旧值必须原样保留。
            police_styles.police_lifecycle = Some("police_lifecycle.json".into());
            assert_eq!(entered(police.recent_lines), "6");
            assert_eq!(entered(police.card_width), "320");
            set_text(police.recent_lines, "9");
            set_text(police.card_width, "380");
            police.apply(&mut police_styles)?;
            assert_eq!(police_styles.recent_police_lines(), 9);
            assert_eq!(police_styles.police_card_width(), 380);
            assert_eq!(
                police_styles.police_lifecycle(),
                Some("police_lifecycle.json")
            );
            assert_eq!(police_styles.police_idle_seconds(), 35);
            // 原版警频支持 1–10 条；11 及以上仍要报错。
            set_text(police.recent_lines, "1");
            police.apply(&mut police_styles)?;
            assert_eq!(police_styles.recent_police_lines(), 1);
            set_text(police.recent_lines, "10");
            police.apply(&mut police_styles)?;
            assert_eq!(police_styles.recent_police_lines(), 10);
            set_text(police.recent_lines, "11");
            assert!(police.apply(&mut police_styles).is_err());
            set_text(police.recent_lines, "9");
            police.apply(&mut police_styles)?;
            // 切到动态状态卡：显示固定的 3 条并灰掉显示条数、多条保留和卡片宽度，
            // 保存不覆盖静态外观的设置；切回静态恢复原来的选择。
            let mut dynamic_styles = police_styles.clone();
            dynamic_styles.police_feed = PoliceFeedMode::Latest;
            dynamic_styles.police_recent_lines = Some(9);
            dynamic_styles.police_card_width = Some(400);
            unsafe { SendMessageW(police.card_style, CB_SETCURSEL, 1, 0) };
            police.sync_style();
            assert_eq!(entered(police.recent_lines), "3");
            assert_eq!(unsafe { IsWindowEnabled(police.feed) }, 0);
            assert_eq!(unsafe { IsWindowEnabled(police.recent_lines) }, 0);
            assert_eq!(unsafe { IsWindowEnabled(police.card_width) }, 0);
            // 停用控件里的残留文本即使不合法，也不能挡住保存或覆盖旧值。
            set_text(police.card_width, "999");
            police.apply(&mut dynamic_styles)?;
            assert_eq!(dynamic_styles.police_card_style, PoliceCardStyle::Upstream);
            assert_eq!(dynamic_styles.police_feed, PoliceFeedMode::Latest);
            assert_eq!(dynamic_styles.recent_police_lines(), 9);
            assert_eq!(dynamic_styles.police_card_width(), 400);
            set_text(police.card_width, "380");
            unsafe { SendMessageW(police.card_style, CB_SETCURSEL, 0, 0) };
            police.sync_style();
            assert_eq!(entered(police.recent_lines), "9");
            assert_eq!(entered(police.card_width), "380");
            assert_eq!(unsafe { IsWindowEnabled(police.feed) }, 1);
            assert_eq!(unsafe { IsWindowEnabled(police.recent_lines) }, 1);
            assert_eq!(unsafe { IsWindowEnabled(police.card_width) }, 1);
            set_text(police.recent_lines, "13");
            assert!(police.apply(&mut police_styles).is_err());
            set_text(police.recent_lines, "6");
            set_text(police.card_width, "500");
            assert!(police.apply(&mut police_styles).is_err());
            set_text(police.card_width, "320");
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
            // 歌词音符：留空为默认 ♪，单个字符（含增补平面字符）可保存，多个字符报错。
            assert_eq!(entered(styles.lyrics_note), "");
            assert_eq!(styles.values()?.blocks.lyrics.music_note, None);
            assert_eq!(styles.values()?.blocks.lyrics.music_note(), '♪');
            set_text(styles.lyrics_note, "♫");
            assert_eq!(styles.values()?.blocks.lyrics.music_note, Some("♫".into()));
            set_text(styles.lyrics_note, " ♪♪ ");
            assert!(styles.values().is_err());
            set_text(styles.lyrics_note, "");
            assert_eq!(styles.values()?.blocks.lyrics.music_note, None);
            // 字幕历史下拉框：选中第二项保存为 Keep，切回第一项恢复 Clear。
            unsafe { SendMessageW(styles.caption_history, CB_SETCURSEL, 1, 0) };
            assert_eq!(styles.values()?.caption_history, CaptionHistory::Keep);
            unsafe { SendMessageW(styles.caption_history, CB_SETCURSEL, 0, 0) };
            assert_eq!(styles.values()?.caption_history, CaptionHistory::Clear);
            // 音频同步和字间距一样：清空按 0 算，越界才报错。
            set_text(styles.offsets[0], "");
            assert_eq!(styles.values()?.radio.offset_ms, 0);
            set_text(styles.offsets[0], "5001");
            assert!(styles.values().is_err());
            set_text(styles.offsets[0], "1200");
            assert_eq!(styles.values()?.radio.offset_ms, 1200);
            let mut appearance = AppearancePage::create(parent, module, &initial, &directory)?;
            // 只有不透明度是显式默认值（100）；颜色与四格字号都留空，
            // 也就是「跟内置默认走」，默认色值只出现在灰字提示里。
            assert_eq!(
                appearance.rows[0].map(entered),
                ["", "100", "", "", "100", ""]
            );
            let mut draft = initial.subtitle_styles.clone();
            appearance.apply(&mut draft)?;
            assert_eq!(draft.blocks, initial.subtitle_styles.blocks);
            assert!(appearance
                .secondary
                .into_iter()
                .all(|input| entered(input).is_empty()));
            set_text(appearance.secondary[0], "25");
            set_text(appearance.secondary[1], "21");
            appearance.apply(&mut draft)?;
            assert_eq!(draft.blocks.police_radio.secondary_text_size, Some(25));
            assert_eq!(draft.blocks.police_status.secondary_text_size, Some(21));
            set_text(appearance.rows[0][0], "#998877");
            assert_eq!(appearance.swatch_effective(0), ([0x99, 0x88, 0x77], true));
            set_text(appearance.rows[0][0], "#99");
            assert!(!appearance.swatch_effective(0).1);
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
            // 没填过的字号还是空的：填了颜色不会顺手把派生值写成数字。
            assert!(entered(appearance.rows[0][2]).is_empty());
            assert!(entered(appearance.rows[0][5]).is_empty());
            // 联动回归：电台正文字号填成 40，保存后再重填，只有这一格是数字，
            // 同区域的段名和其他四个区域都不会被派生值改写。
            set_text(appearance.rows[0][5], "40");
            let mut pinned = initial.subtitle_styles.clone();
            appearance.apply(&mut pinned)?;
            assert_eq!(pinned.blocks.dialogue.text_size, Some(40));
            // 老配置的 lyrics_size 正在生效时，不动歌词就保存不能把它清掉；
            // 真的改了歌词正文字号才清掉旧字段。
            let mut legacy = initial.subtitle_styles.clone();
            legacy.lyrics_size = Some(40);
            let legacy_settings = Settings {
                subtitle_styles: legacy.clone(),
                ..initial.clone()
            };
            let legacy_page = AppearancePage::create(parent, module, &legacy_settings, &directory)?;
            let mut kept = legacy.clone();
            legacy_page.apply(&mut kept)?;
            assert_eq!(kept.lyrics_size, Some(40));
            assert_eq!(kept.blocks.lyrics.text_size, None);
            // Module::ALL 顺序：0 对白、1 歌词、2 NPC、3 警频、4 警情卡。
            set_text(legacy_page.rows[1][5], "32");
            legacy_page.apply(&mut kept)?;
            assert_eq!(kept.lyrics_size, None);
            assert_eq!(kept.blocks.lyrics.text_size, Some(32));
            let changed = Settings {
                text_size: 36,
                subtitle_styles: pinned,
                ..initial.clone()
            };
            appearance.fill(&changed, None);
            assert_eq!(entered(appearance.rows[0][5]), "40");
            assert!(entered(appearance.rows[0][2]).is_empty());
            assert!(entered(appearance.rows[1][5]).is_empty());
            assert!(entered(appearance.rows[3][5]).is_empty());
            // 「放不下时自动缩字」五区域原本不一致时：没动复选框就保存，
            // 不能把各区域的值悄悄统一；真的切换了复选框才写到全部区域。
            let mut mixed = initial.clone();
            mixed.subtitle_styles.blocks.dialogue.fit_text = Some(true);
            for area in [
                Module::Lyrics,
                Module::Npc,
                Module::PoliceRadio,
                Module::PoliceStatus,
            ] {
                mixed.subtitle_styles.blocks.get_mut(area).fit_text = Some(false);
            }
            let mixed_page = AppearancePage::create(parent, module, &mixed, &directory)?;
            assert!(unsafe { SendMessageW(mixed_page.fit, BM_GETCHECK, 0, 0) } == 1);
            let mut kept_fit = mixed.subtitle_styles.clone();
            mixed_page.apply(&mut kept_fit)?;
            assert_eq!(kept_fit.blocks, mixed.subtitle_styles.blocks);
            set_checked(mixed_page.fit, false);
            mixed_page.apply(&mut kept_fit)?;
            assert!(Module::ALL
                .iter()
                .all(|area| !kept_fit.blocks.get(*area).fit_text()));
            set_checked(form.show_subtitles, false);
            // 勾着「使用导入的 HUD 布局」时可以选文件；取消勾选后路径和按钮一起灰显。
            assert_eq!(unsafe { IsWindowEnabled(form.layout_file) }, 1);
            assert_eq!(unsafe { IsWindowEnabled(form.browse_layout) }, 1);
            set_checked(form.use_layout, false);
            form.refresh_layout(&directory);
            assert_eq!(unsafe { IsWindowEnabled(form.layout_file) }, 0);
            assert_eq!(unsafe { IsWindowEnabled(form.browse_layout) }, 0);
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
                initial.npc_completion_startup,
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
                    initial.npc_completion_startup,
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
