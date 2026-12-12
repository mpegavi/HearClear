//! HearClear 设置界面（Dioxus desktop）。
//!
//! 这里没有另起一套配置模型：整份界面读写的是 `hearclear::Settings`，
//! 也就是 `hearclear.json` 本身，校验走同一个 `Settings::validate`。
//! 换句话说，这个窗口里改的每一项，HUD 装进去以后读到的就是它。

// 发布版不要牵着黑框控制台窗口跑。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;
mod jobs;

use dioxus::prelude::*;
use hearclear::install::Pack;
use hearclear::radio::Channel;
use hearclear::release_catalog::Catalog;
use hearclear::{
    BlockStyle, BlockStyles, Display, LyricsMode, LyricsPosition, NpcMode, PoliceDisplay,
    PoliceFeedMode, Settings, SubtitlePosition, MAX_FONT_SIZE, MIN_FONT_SIZE,
};
use std::path::{Path, PathBuf};

const CSS: &str = concat!(
    include_str!("design/tokens.css"),
    "\n",
    include_str!("design/app.css"),
    "\n",
    include_str!("ui.css")
);

/// 画布设计尺寸。HUD 的位置和尺寸都以这一个坐标系为准。
const STAGE_W: f64 = 1920.0;
const STAGE_H: f64 = 1080.0;
/// 预览画布在窗口里的实际宽度（px）。拖动时用它把鼠标位移换算回设计尺寸。
const STAGE_CSS_W: f64 = 880.0;
/// 画布上一像素等于多少屏幕像素：1920 设计宽度压到 880 的 CSS 宽度。
const CANVAS_SCALE: f64 = STAGE_CSS_W / STAGE_W;

// ─────────────────────────── 入口 ───────────────────────────

fn main() {
    // 有参数就是命令行（装库、应用增量包），没有就开界面。以前这分成两个 exe。
    let args: Vec<String> = std::env::args().skip(1).collect();
    if cli::is_command_line(&args) {
        #[cfg(windows)]
        attach_console();
        match cli::run(args) {
            Some(Ok(())) => std::process::exit(0),
            Some(Err(message)) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
            None => std::process::exit(0),
        }
    }
    open_window();
}

/// 发布版是窗口子系统：从 cmd 里跑命令行时把父控制台接过来，进度才看得见。
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn open_window() {
    let window = dioxus::desktop::WindowBuilder::new()
        .with_title("HearClear 设置")
        .with_inner_size(dioxus::desktop::LogicalSize::new(1280.0, 800.0))
        .with_min_inner_size(dioxus::desktop::LogicalSize::new(1080.0, 700.0));
    let config = dioxus::desktop::Config::new().with_window(window);
    dioxus::LaunchBuilder::desktop()
        .with_cfg(config)
        .launch(SettingsApp);
}

fn config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HEARCLEAR_CONFIG") {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("hearclear.json")))
        .unwrap_or_else(|| PathBuf::from("hearclear.json"))
}

// ─────────────────────────── 页面 ───────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Channels,
    Layout,
    Fonts,
    Colors,
    Police,
    Downloads,
    About,
}

impl Page {
    fn slug(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Channels => "channels",
            Self::Layout => "layout",
            Self::Fonts => "fonts",
            Self::Colors => "colors",
            Self::Police => "police",
            Self::Downloads => "downloads",
            Self::About => "about",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::Channels => "频道状态",
            Self::Layout => "位置预览",
            Self::Fonts => "字体与同步",
            Self::Colors => "配色与字号",
            Self::Police => "警频与警情",
            Self::Downloads => "资源下载",
            Self::About => "关于",
        }
    }

    fn lead(self) -> &'static str {
        match self {
            Self::General => "资源目录、语言和两个热键。",
            Self::Channels => "每个通道的开关与快捷键。",
            Self::Layout => "拖动画布上的区域，松手就写进 hearclear.json。",
            Self::Fonts => "每个区域的字体、字间距和各通道的时间微调。",
            Self::Colors => "每个区域的颜色、不透明度、字号与自动缩字。",
            Self::Police => "警频播报与警情卡怎么显示。",
            Self::Downloads => "字幕库装在哪里、装了什么版本。",
            Self::About => "版本信息与更新检查。",
        }
    }

    const GROUPS: [(&'static str, &'static [Self]); 3] = [
        ("界面", &[Self::General, Self::Channels, Self::Layout]),
        ("显示", &[Self::Fonts, Self::Colors, Self::Police]),
        ("资源", &[Self::Downloads, Self::About]),
    ];
}

// ─────────────────────────── 应用状态 ───────────────────────────

#[derive(Clone, Copy)]
struct App {
    /// 正在编辑的配置。
    draft: Signal<Settings>,
    /// 打开窗口时的配置，用来判断「改没改」和「取消」。
    original: Signal<Settings>,
    page: Signal<Page>,
    status: Signal<Option<(bool, String)>>,
    drag: Signal<Option<Drag>>,
    /// 画布上选中的那块区域（没拖也在，方便按键微调）。
    selected: Signal<Option<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gesture {
    /// 拖框本身：改位置。
    Move,
    /// 拖把手：按边改大小（左/右/上/下可以同时动）。
    Resize {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
}

/// 八个把手：类名 + 动了哪几条边。
const HANDLES: [(&str, Gesture); 8] = [
    (
        "nw",
        Gesture::Resize {
            left: true,
            right: false,
            top: true,
            bottom: false,
        },
    ),
    (
        "n",
        Gesture::Resize {
            left: false,
            right: false,
            top: true,
            bottom: false,
        },
    ),
    (
        "ne",
        Gesture::Resize {
            left: false,
            right: true,
            top: true,
            bottom: false,
        },
    ),
    (
        "w",
        Gesture::Resize {
            left: true,
            right: false,
            top: false,
            bottom: false,
        },
    ),
    (
        "e",
        Gesture::Resize {
            left: false,
            right: true,
            top: false,
            bottom: false,
        },
    ),
    (
        "sw",
        Gesture::Resize {
            left: true,
            right: false,
            top: false,
            bottom: true,
        },
    ),
    (
        "s",
        Gesture::Resize {
            left: false,
            right: false,
            top: false,
            bottom: true,
        },
    ),
    (
        "se",
        Gesture::Resize {
            left: false,
            right: true,
            top: false,
            bottom: true,
        },
    ),
];

/// 九宫格对齐：贴到画面边缘或中线，留 4% 呼吸位。
const ANCHORS: [(&str, f64, f64); 9] = [
    ("左上", 0.0, 0.0),
    ("上中", 0.5, 0.0),
    ("右上", 1.0, 0.0),
    ("左中", 0.0, 0.5),
    ("居中", 0.5, 0.5),
    ("右中", 1.0, 0.5),
    ("左下", 0.0, 1.0),
    ("下中", 0.5, 1.0),
    ("右下", 1.0, 1.0),
];
const ANCHOR_MARGIN: f64 = 0.04;

#[derive(Clone, Copy)]
struct Drag {
    module: usize,
    gesture: Gesture,
    start: (f64, f64),
    origin: [f64; 4],
}

/// 画布上最小的一块区域（设计像素），再小就抓不住了。
const MIN_PICK_W: f64 = 80.0;
const MIN_PICK_H: f64 = 40.0;
/// 拖动时对齐到 4 px 网格，画面比例存进配置后也不会出现 0.1234 这种数。
const SNAP: f64 = 4.0;

fn snap(value: f64) -> f64 {
    (value / SNAP).round() * SNAP
}

impl App {
    fn dirty(&self) -> bool {
        *self.draft.read() != *self.original.read()
    }

    fn snapshot(&self) -> Settings {
        self.draft.read().clone()
    }

    fn save(&mut self) {
        let settings = self.draft.read().clone();
        if let Err(error) = settings.validate() {
            self.status.set(Some((false, format!("没有保存：{error}"))));
            return;
        }
        let path = config_path();
        match settings.save(&path) {
            Ok(()) => {
                self.original.set(settings);
                self.status
                    .set(Some((true, format!("已写入 {}", path.display()))));
            }
            Err(error) => self.status.set(Some((false, format!("写不进去：{error}")))),
        }
    }

    fn revert(&mut self) {
        self.draft.set(self.original.read().clone());
        self.status.set(None);
    }
}

// ─────────────────────────── 根组件 ───────────────────────────

/// 侧栏图标：内联 SVG，跟着链接色走，不额外引一套图标字体。
fn page_icon(page: Page) -> &'static str {
    match page {
        Page::General => {
            r#"<svg viewBox="0 0 24 24"><path d="M4 7h8M16 7h4M4 12h4M12 12h8M4 17h12M20 17h0"/><circle cx="14" cy="7" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="17" r="2"/></svg>"#
        }
        Page::Channels => r#"<svg viewBox="0 0 24 24"><path d="M5 20V11M12 20V4M19 20V14"/></svg>"#,
        Page::Layout => {
            r#"<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 10h18M9 10v10"/></svg>"#
        }
        Page::Fonts => {
            r#"<svg viewBox="0 0 24 24"><path d="M4 19l6-14 6 14M7 14h6"/><path d="M17 19h4"/></svg>"#
        }
        Page::Colors => {
            r#"<svg viewBox="0 0 24 24"><path d="M12 3l5 6a6.4 6.4 0 1 1-10 0z"/></svg>"#
        }
        Page::Police => {
            r#"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="2.5"/><path d="M7.2 7.2a7 7 0 0 0 0 9.6M16.8 7.2a7 7 0 0 1 0 9.6"/></svg>"#
        }
        Page::Downloads => {
            r#"<svg viewBox="0 0 24 24"><path d="M12 4v10M8 11l4 4 4-4M4 19h16"/></svg>"#
        }
        Page::About => {
            r#"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.4v.6"/></svg>"#
        }
    }
}

/// 截图与排错用：`HEARCLEAR_SETTINGS_PAGE=downloads` 可以直接开在某一页。
fn initial_page() -> Page {
    let Ok(wanted) = std::env::var("HEARCLEAR_SETTINGS_PAGE") else {
        return Page::General;
    };
    Page::GROUPS
        .iter()
        .flat_map(|(_, pages)| pages.iter().copied())
        .find(|page| page.slug() == wanted.trim())
        .unwrap_or(Page::General)
}

/// 随包带的窄体字：标题、数字、卡片小标题都用它，系统字体只兜底。
fn font_face_css() -> String {
    format!(
        "@font-face{{font-family:'HCRoboto';font-weight:400;font-display:swap;src:url('{}') format('truetype')}}\n@font-face{{font-family:'HCRoboto';font-weight:500;font-display:swap;src:url('{}') format('truetype')}}",
        asset!("/assets/fonts/RobotoCondensed-Regular.ttf"),
        asset!("/assets/fonts/RobotoCondensed-Medium.ttf"),
    )
}

#[component]
fn SettingsApp() -> Element {
    let path = config_path();
    let loaded = Settings::read(&path).unwrap_or_default();
    let app = use_context_provider(|| App {
        draft: Signal::new(loaded.clone()),
        original: Signal::new(loaded),
        page: Signal::new(initial_page()),
        status: Signal::new(None),
        drag: Signal::new(None),
        selected: Signal::new(None),
    });

    let page = *app.page.read();
    let dirty = app.dirty();

    rsx! {
        document::Title { "HearClear 设置" }
        style { dangerous_inner_html: "{font_face_css()}{CSS}" }
        div { class: "window",
            div { class: "titlebar",
                div { class: "tb-mark", "HC" }
                div { class: "tb-title", "HearClear 设置" }
                div { class: "tb-sub", "/ {page.title()}" }
                div { class: "tb-spacer" }
                div { class: "tb-chip", "v{hearclear::VERSION}" }
            }
            div { class: "body",
                nav { class: "rail",
                    div { class: "wordmark",
                        div { class: "wordmark-name", "HearClear" }
                        div { class: "wordmark-by", "字幕设置" }
                    }
                    for (group, pages) in Page::GROUPS {
                        div { class: "rail-section", "{group}" }
                        for item in pages.iter().copied() {
                            div {
                                class: if item == page { "nav-item is-active" } else { "nav-item" },
                                onclick: move |_| {
                                    let mut page = app.page;
                                    page.set(item);
                                },
                                span { class: "ico", dangerous_inner_html: page_icon(item) }
                                "{item.title()}"
                            }
                        }
                    }
                }
                main { class: "pane",
                    div { class: "pane-head",
                        h1 { "{page.title()}" }
                        p { "{page.lead()}" }
                    }
                    div { class: "pane-body",
                        match page {
                            Page::General => rsx! { GeneralPage {} },
                            Page::Channels => rsx! { ChannelsPage {} },
                            Page::Layout => rsx! { LayoutPage {} },
                            Page::Fonts => rsx! { FontsPage {} },
                            Page::Colors => rsx! { ColorsPage {} },
                            Page::Police => rsx! { PolicePage {} },
                            Page::Downloads => rsx! { DownloadsPage {} },
                            Page::About => rsx! { AboutPage {} },
                        }
                    }
                    div { class: "pane-foot",
                        span { class: "hint",
                            span { class: "dot" }
                            if let Some((ok, text)) = app.status.read().clone() {
                                span {
                                    class: if ok { "status ok" } else { "status bad" },
                                    "{text}"
                                }
                            } else {
                                "改动写进 hearclear.json，HUD 重载后生效。"
                            }
                        }
                        if page != Page::About && page != Page::Downloads {
                            button {
                                class: "btn",
                                disabled: !dirty,
                                onclick: move |_| {
                                    let mut app = app;
                                    app.revert();
                                },
                                "取消"
                            }
                            button {
                                class: "btn btn-primary",
                                disabled: !dirty,
                                onclick: move |_| {
                                    let mut app = app;
                                    app.save();
                                },
                                "保存"
                            }
                        } else {
                            span { class: "hint-right", "这一页不需要保存。" }
                        }
                    }
                }
            }
        }
    }
}

// ─────────────────────────── 通用 ───────────────────────────

#[component]
fn GeneralPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };

    let language = settings.language.clone();
    let hotkey = |value: &Option<hearclear::hotkey::Hotkey>| {
        value
            .as_ref()
            .map(|hotkey| hotkey.to_string())
            .unwrap_or_default()
    };

    rsx! {
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "资源与语言" } }
            div { class: "card-body",
                div { class: "field",
                    span { class: "label", "GameSub 目录" }
                    div { class: "inline",
                        input {
                            class: "input mono",
                            value: settings.resource_dir.display().to_string(),
                            onchange: move |event: FormEvent| set(&|s: &mut Settings| s.resource_dir = event.value().clone().into()),
                        }
                        button {
                            class: "btn btn-sm",
                            onclick: move |_| {
                                if let Some(dir) = rfd::FileDialog::new()
                                    .set_title("选择 GameSub 目录")
                                    .pick_folder()
                                {
                                    set(&|s: &mut Settings| s.resource_dir = dir.clone());
                                }
                            },
                            "选择…"
                        }
                    }
                    span { class: "unit", "游戏 mods 下的 GameSub；字幕库装在这里。" }
                }
                Choice {
                    label: "字幕语言",
                    options: vec!["简体中文".to_string(), "繁體中文".to_string()],
                    selected: usize::from(language == "zh-Hant"),
                    hint: "决定读哪一份字幕库。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.language = if index == 1 { "zh-Hant".into() } else { "zh-Hans".into() };
                    }),
                }
                Choice {
                    label: "显示方式",
                    options: vec!["译文".to_string(), "原文".to_string(), "原文 + 译文".to_string()],
                    selected: match settings.display {
                        Display::Translation => 0,
                        Display::Source => 1,
                        Display::Bilingual => 2,
                    },
                    hint: "双语会占两行，注意和位置预览里的换行宽度配合。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.display = match index {
                            1 => Display::Source,
                            2 => Display::Bilingual,
                            _ => Display::Translation,
                        };
                    }),
                }
            }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "热键" } }
            div { class: "card-body",
                HotkeyField {
                    label: "打开设置",
                    value: hotkey(&settings.settings_hotkey),
                    hint: "点一下这个框，然后按组合键；Esc 或退格清空。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        s.settings_hotkey = value.parse().ok();
                    }),
                }
                HotkeyField {
                    label: "显示 / 隐藏字幕",
                    value: hotkey(&settings.toggle_hotkey),
                    hint: "游戏中随时可以按。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        s.toggle_hotkey = value.parse().ok();
                    }),
                }
            }
            div { class: "card-note", "格式如 Ctrl+Shift+F10。留空即不绑定。" }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "画面" } }
            div { class: "card-body",
                Toggle {
                    label: "显示字幕",
                    on: settings.show_subtitles,
                    hint: "总开关，关掉后整层不画。",
                    onchange: move |value: bool| set(&|s: &mut Settings| s.show_subtitles = value),
                }
                TextField {
                    label: "基础字号",
                    narrow: true,
                    value: format!("{}", settings.text_size),
                    hint: "各区域没单独填字号时用它；清空会回到 30。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        if let Ok(number) = value.trim().parse::<i32>() {
                            s.text_size = number.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                        }
                    }),
                }
                TextField {
                    label: "底部留白",
                    narrow: true,
                    value: format!("{:.0}", settings.bottom_margin),
                    hint: "像素。给游戏自己的字幕留位置。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        if let Ok(number) = value.trim().parse() {
                            s.bottom_margin = number;
                        }
                    }),
                }
                Toggle {
                    label: "使用导入的 HUD 布局",
                    on: settings.use_custom_layout,
                    hint: "拖过的位置、缩放、换行宽度优先于布局文件。",
                    onchange: move |value: bool| set(&|s: &mut Settings| s.use_custom_layout = value),
                }
            }
        }
    }
}

// ─────────────────────────── 频道状态 ───────────────────────────

#[component]
fn ChannelsPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };

    let rows: [(Channel, bool, &str, &str); 4] = [
        (
            Channel::Radio,
            settings.channels.radio,
            "电台 / 播客",
            "radio_unified",
        ),
        (
            Channel::Music,
            settings.channels.music,
            "音乐 / 歌词",
            "music",
        ),
        (Channel::Npc, settings.channels.npc, "路人对白", "npc"),
        (
            Channel::Police,
            settings.channels.police,
            "警频播报",
            "police_unified",
        ),
    ];
    let hotkeys = settings.channel_hotkeys();
    let card_on = settings.subtitle_styles.police_display != PoliceDisplay::RadioOnly;

    rsx! {
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "通道" }
                span { class: "spacer" }
                span { class: "badge", "5 个" }
            }
            div { class: "card-body",
                div { class: "tr cols-channels",
                    div { class: "th", "通道" }
                    div { class: "th", "启用" }
                    div { class: "th", "快捷键" }
                    div { class: "th", "显示方式" }
                }
                for (index, (channel, on, name, note)) in rows.iter().copied().enumerate() {
                    div { key: "{index}", class: "tr cols-channels",
                        div { class: "area-name", "{name}" small { "{note}" } }
                        div {
                            span {
                                class: if on { "switch on" } else { "switch" },
                                onclick: move |_| set(&|s: &mut Settings| match channel {
                                    Channel::Radio => s.channels.radio = !s.channels.radio,
                                    Channel::Music => s.channels.music = !s.channels.music,
                                    Channel::Npc => s.channels.npc = !s.channels.npc,
                                    Channel::Police => s.channels.police = !s.channels.police,
                                }),
                            }
                        }
                        KeyInput {
                            value: hotkeys[index].as_ref().map(|h| h.to_string()).unwrap_or_default(),
                            onchange: move |text: String| set(&|s: &mut Settings| {
                                let mut list = s.channel_hotkeys.unwrap_or([None; 4]);
                                list[index] = text.parse().ok();
                                s.channel_hotkeys = Some(list);
                            }),
                        }
                        select {
                            class: "select",
                            value: match channel_style(&settings, channel).display {
                                None => "0",
                                Some(Display::Translation) => "1",
                                Some(Display::Source) => "2",
                                Some(Display::Bilingual) => "3",
                            },
                            onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                let picked = match event.value().as_str() {
                                    "1" => Some(Display::Translation),
                                    "2" => Some(Display::Source),
                                    "3" => Some(Display::Bilingual),
                                    _ => None,
                                };
                                match channel {
                                    Channel::Radio => s.subtitle_styles.radio.display = picked,
                                    Channel::Music => s.subtitle_styles.music.display = picked,
                                    Channel::Npc => s.subtitle_styles.npc.display = picked,
                                    Channel::Police => s.subtitle_styles.police.display = picked,
                                }
                            }),
                            option { value: "0", "跟随全局" }
                            option { value: "1", "译文" }
                            option { value: "2", "原文" }
                            option { value: "3", "双语" }
                        }
                    }
                }
                div { class: "tr cols-channels",
                    div { class: "area-name", "警情卡" small { "police_status" } }
                    div {
                        span {
                            class: if card_on { "switch on" } else { "switch" },
                            onclick: move |_| set(&|s: &mut Settings| {
                                s.subtitle_styles.police_display =
                                    if s.subtitle_styles.police_display == PoliceDisplay::RadioOnly {
                                        PoliceDisplay::RadioAndCard
                                    } else {
                                        PoliceDisplay::RadioOnly
                                    };
                            }),
                        }
                    }
                    div { class: "mono quiet", "跟随「警频与警情」页" }
                }
            }
            div { class: "card-note", "关掉某个通道后，它不再占用识别线程，CPU 占用会更低。" }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "其他显示选项" } }
            div { class: "card-body",
                Toggle {
                    label: "歌词动效",
                    on: settings.steady_lyrics,
                    hint: "减少歌词动态效果（换句时直接切换）",
                    onchange: move |value: bool| set(&|s: &mut Settings| s.steady_lyrics = value),
                }
                Toggle {
                    label: "声道差过滤",
                    on: settings.media_stereo_filter,
                    hint: "左右相差超过 8 dB 时隐藏车外电台，以及耳机外的播客和歌词",
                    onchange: move |value: bool| set(&|s: &mut Settings| s.media_stereo_filter = value),
                }
                Choice {
                    label: "路人对白模式",
                    options: vec![
                        "补全下一句（听不清时按对白目录补）".to_string(),
                        "只显示有音频依据的句子（可能漏句）".to_string(),
                    ],
                    selected: usize::from(settings.npc_mode == NpcMode::Precision),
                    hint: "补全更像对话，精确更不容易出错。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.npc_mode = if index == 1 { NpcMode::Precision } else { NpcMode::Completion };
                    }),
                }
            }
        }
    }
}

// ─────────────────────────── 位置预览 ───────────────────────────

#[derive(Clone, Copy)]
struct Area {
    name: &'static str,
    sample: &'static str,
    rect: [f64; 4],
}

/// 五个区域的默认矩形（设计尺寸）。配置里没写位置时用它们。
const AREAS: [Area; 5] = [
    Area {
        name: "电台 / 播客",
        sample: "欢迎收听自由城之声，接下来这首歌来自洛圣都的深夜频道，送给还在路上的你。",
        rect: [200.0, 630.0, 620.0, 120.0],
    },
    Area {
        name: "音乐 / 歌词",
        sample: "我在城市里醒来，霓虹还在闪，脚步声散在雨里。",
        rect: [1080.0, 700.0, 620.0, 100.0],
    },
    Area {
        name: "路人 / 对白",
        sample: "你看见刚才那辆车往哪边开走了吗？白色那辆，开得飞快。",
        rect: [380.0, 470.0, 620.0, 90.0],
    },
    Area {
        name: "警频播报",
        sample: "10-4 已收到，正在前往维斯普奇海滩，请求后援。",
        rect: [1240.0, 170.0, 520.0, 140.0],
    },
    Area {
        name: "警情卡",
        sample: "02:14　维斯普奇海滩　两名嫌疑人驾驶白色轿车逃离，方向朝北。",
        rect: [1240.0, 350.0, 520.0, 300.0],
    },
];

fn block(styles: &BlockStyles, index: usize) -> &BlockStyle {
    match index {
        0 => &styles.dialogue,
        1 => &styles.lyrics,
        2 => &styles.npc,
        3 => &styles.police_radio,
        _ => &styles.police_status,
    }
}

fn block_mut(styles: &mut BlockStyles, index: usize) -> &mut BlockStyle {
    match index {
        0 => &mut styles.dialogue,
        1 => &mut styles.lyrics,
        2 => &mut styles.npc,
        3 => &mut styles.police_radio,
        _ => &mut styles.police_status,
    }
}

/// 按下：记住起点、原始矩形和这次是拖位置还是拖大小。
fn drag_from(app: App, module: usize, rect: [f64; 4], gesture: Gesture, event: PointerEvent) {
    let point = event.data().client_coordinates();
    let mut drag = app.drag;
    drag.set(Some(Drag {
        module,
        gesture,
        start: (point.x, point.y),
        origin: rect,
    }));
    let mut selected = app.selected;
    selected.set(Some(module));
}

/// 拖动：换算回 1920×1080 的像素，对齐 4 px 网格，再折成 hearclear.json 里的比例。
fn drag_to(app: App, event: PointerEvent) {
    let Some(current) = *app.drag.read() else {
        return;
    };
    let point = event.data().client_coordinates();
    let scale = STAGE_W / STAGE_CSS_W;
    let dx = (point.x - current.start.0) * scale;
    let dy = (point.y - current.start.1) * scale;
    let [x, y, w, h] = resolve_drag(current.gesture, current.origin, dx, dy);
    let module = current.module;
    let mut draft = app.draft;
    draft.with_mut(|s: &mut Settings| {
        let style = block_mut(&mut s.subtitle_styles.blocks, module);
        style.position = Some(hearclear::HudPosition {
            x: x / STAGE_W,
            y: y / STAGE_H,
        });
        style.size = Some(hearclear::HudSize {
            width: w / STAGE_W,
            height: h / STAGE_H,
        });
    });
}

/// 拖到位之后的矩形（设计像素）：对齐 4 px 网格，夹在画面里，最小 80×40。
fn resolve_drag(gesture: Gesture, origin: [f64; 4], dx: f64, dy: f64) -> [f64; 4] {
    let [ox, oy, ow, oh] = origin;
    match gesture {
        Gesture::Move => {
            let x = snap(ox + dx).clamp(0.0, (STAGE_W - ow).max(0.0));
            let y = snap(oy + dy).clamp(0.0, (STAGE_H - oh).max(0.0));
            [x, y, ow, oh]
        }
        Gesture::Resize {
            left,
            right,
            top,
            bottom,
        } => {
            let mut x = snap(ox);
            let mut y = snap(oy);
            let mut w = snap(ow);
            let mut h = snap(oh);
            if left {
                let edge = snap(ox + dx).clamp(0.0, ox + ow - MIN_PICK_W);
                w = ow + (ox - edge);
                x = edge;
            }
            if right {
                w = snap(ow + dx).clamp(MIN_PICK_W, STAGE_W - ox);
            }
            if top {
                let edge = snap(oy + dy).clamp(0.0, oy + oh - MIN_PICK_H);
                h = oh + (oy - edge);
                y = edge;
            }
            if bottom {
                h = snap(oh + dy).clamp(MIN_PICK_H, STAGE_H - oy);
            }
            [x, y, w, h]
        }
    }
}

/// 贴到九宫格的一格：按当前宽高算位置，四角留 4% 呼吸位。
fn anchor(app: App, module: usize, ax: f64, ay: f64) {
    let mut draft = app.draft;
    draft.with_mut(|s: &mut Settings| {
        let base = AREAS[module].rect;
        let style = block_mut(&mut s.subtitle_styles.blocks, module);
        let w = style.size.map(|v| v.width * STAGE_W).unwrap_or(base[2]);
        let h = style.size.map(|v| v.height * STAGE_H).unwrap_or(base[3]);
        let margin_x = ANCHOR_MARGIN * STAGE_W;
        let margin_y = ANCHOR_MARGIN * STAGE_H;
        let x = (margin_x + (STAGE_W - 2.0 * margin_x - w) * ax).clamp(0.0, STAGE_W - w);
        let y = (margin_y + (STAGE_H - 2.0 * margin_y - h) * ay).clamp(0.0, STAGE_H - h);
        style.position = Some(hearclear::HudPosition {
            x: x / STAGE_W,
            y: y / STAGE_H,
        });
    });
}

/// 方向键微调：1 px，按住 ⇧ 是 10 px。
fn nudge(app: App, module: usize, dx: f64, dy: f64) {
    let mut draft = app.draft;
    draft.with_mut(|s: &mut Settings| {
        let style = block_mut(&mut s.subtitle_styles.blocks, module);
        let current = style.position.unwrap_or(hearclear::HudPosition {
            x: AREAS[module].rect[0] / STAGE_W,
            y: AREAS[module].rect[1] / STAGE_H,
        });
        style.position = Some(hearclear::HudPosition {
            x: (current.x + dx / STAGE_W).clamp(0.0, 1.0),
            y: (current.y + dy / STAGE_H).clamp(0.0, 1.0),
        });
    });
}

#[component]
fn LayoutPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let drag = *app.drag.read();
    let selected = *app.selected.read();
    let selected = *app.selected.read();

    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };

    let rect_of = |index: usize| -> [f64; 4] {
        let style = block(&settings.subtitle_styles.blocks, index);
        let base = AREAS[index].rect;
        // 配置里存的是画面比例（0–1），画布上画的是 1920×1080 的像素。
        let x = style.position.map(|p| p.x * STAGE_W).unwrap_or(base[0]);
        let y = style.position.map(|p| p.y * STAGE_H).unwrap_or(base[1]);
        let w = style.size.map(|s| s.width * STAGE_W).unwrap_or(base[2]);
        let h = style.size.map(|s| s.height * STAGE_H).unwrap_or(base[3]);
        [x, y, w, h]
    };

    let stage_style = format!(
        "width: {STAGE_CSS_W}px; height: {:.1}px;",
        STAGE_CSS_W / 16.0 * 9.0
    );

    let picks: Vec<Pick> = AREAS
        .iter()
        .copied()
        .enumerate()
        .map(|(index, area)| {
            let style = block(&settings.subtitle_styles.blocks, index);
            let scale = style.scale.unwrap_or(1.0);
            let body = f64::from(style.text_size.unwrap_or(settings.text_size)) * scale;
            let heading = f64::from(
                style
                    .heading_text_size
                    .unwrap_or(style.text_size.unwrap_or(settings.text_size) * 8 / 7),
            ) * scale;
            let prefix = f64::from(
                style
                    .paint
                    .prefix_size
                    .unwrap_or(style.text_size.unwrap_or(settings.text_size) * 2 / 3),
            ) * scale;
            Pick {
                index,
                name: area.name,
                sample: area.sample,
                rect: rect_of(index),
                active: drag.map(|d| d.module) == Some(index),
                selected: selected == Some(index),
                size_label: format!("{:.0} × {:.0}", rect_of(index)[2], rect_of(index)[3]),
                font: (body * CANVAS_SCALE).max(4.0),
                line_height: (body * 1.24 * CANVAS_SCALE).max(5.0),
                spacing: f64::from(style.letter_spacing) * CANVAS_SCALE,
                color: rgba(
                    style.paint.body.color,
                    style.paint.body.opacity,
                    [234, 208, 154],
                ),
                heading: (index == 4)
                    .then(|| ("持械抢劫".to_string(), (heading * CANVAS_SCALE).max(4.0))),
                prefix: (index == 4)
                    .then(|| ("路况播报".to_string(), (prefix * CANVAS_SCALE).max(4.0))),
            }
        })
        .collect();

    rsx! {
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "取景" }
                span { class: "spacer" }
                span { class: "badge", "1920 × 1080" }
                button {
                    class: "btn btn-sm",
                    onclick: move |_| {
                        let mut draft = app.draft;
                        draft.with_mut(|s: &mut Settings| {
                            for style in [
                                &mut s.subtitle_styles.blocks.dialogue,
                                &mut s.subtitle_styles.blocks.lyrics,
                                &mut s.subtitle_styles.blocks.npc,
                                &mut s.subtitle_styles.blocks.police_radio,
                                &mut s.subtitle_styles.blocks.police_status,
                            ] {
                                style.position = None;
                                style.size = None;
                            }
                        });
                    },
                    "重置位置"
                }
            }
            div { class: "card-body",
                div {
                    class: "stage",
                    style: "{stage_style}",
                    onpointermove: move |event: PointerEvent| drag_to(app, event),
                    onpointerup: move |_| {
                        let mut drag = app.drag;
                        drag.set(None);
                    },
                    onpointerleave: move |_| {
                        let mut drag = app.drag;
                        drag.set(None);
                    },
                    div { class: "stage-safe" }
                    div { class: "stage-axis axis-v" }
                    div { class: "stage-axis axis-h" }
                    for pick in picks
                        .iter()
                        .filter(|pick| !pick.selected)
                        .chain(picks.iter().filter(|pick| pick.selected))
                        .cloned()
                    {
                        div {
                            key: "{pick.index}",
                            class: match (pick.active, pick.selected) {
                                (true, _) => "hud pick is-dragging",
                                (false, true) => "hud pick is-selected",
                                _ => "hud pick",
                            },
                            style: pick_style(pick.rect),
                            tabindex: "0",
                            onpointerdown: move |event: PointerEvent| drag_from(app, pick.index, pick.rect, Gesture::Move, event),
                            onkeydown: move |event: KeyboardEvent| {
                                let step = if event.modifiers().shift() { 10.0 } else { 1.0 };
                                match event.key() {
                                    Key::ArrowLeft => nudge(app, pick.index, -step, 0.0),
                                    Key::ArrowRight => nudge(app, pick.index, step, 0.0),
                                    Key::ArrowUp => nudge(app, pick.index, 0.0, -step),
                                    Key::ArrowDown => nudge(app, pick.index, 0.0, step),
                                    _ => {}
                                }
                            },
                            span { class: "pick-tag", "{pick.name}" }
                            div { class: "hud-body",
                            if let Some((title, size)) = pick.heading.clone() {
                                div {
                                    class: "hud-heading",
                                    style: "font-size: {size:.1}px; line-height: {size:.1}px; color: {pick.color};",
                                    "{title}"
                                }
                            }
                            if let Some((text, size)) = pick.prefix.clone() {
                                div {
                                    class: "hud-prefix",
                                    style: "font-size: {size:.1}px; line-height: {size:.1}px; color: {pick.color};",
                                    "{text}"
                                }
                            }
                            div {
                                class: "hud-sample",
                                style: "font-size: {pick.font:.1}px; line-height: {pick.line_height:.1}px; color: {pick.color}; letter-spacing: {pick.spacing:.2}px;",
                                "{pick.sample}"
                            }
                            }
                            span { class: "pick-size", "{pick.size_label}" }
                            for (handle, edge) in HANDLES {
                                span {
                                    class: "h h-{handle}",
                                    onpointerdown: move |event: PointerEvent| {
                                        event.stop_propagation();
                                        drag_from(app, pick.index, pick.rect, edge, event);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            div { class: "anchors",
                span { class: "anchors-label", "对齐到" }
                for (label, ax, ay) in ANCHORS {
                    button {
                        class: "anchor-btn",
                        disabled: selected.is_none(),
                        onclick: move |_| {
                            if let Some(module) = selected {
                                anchor(app, module, ax, ay);
                            }
                        },
                        "{label}"
                    }
                }
                span { class: "anchors-hint",
                    match selected {
                        Some(module) => format!("对 {} 生效 · 方向键 1 px，⇧ 加方向键 10 px", AREAS[module].name),
                        None => "先点一下画布上的区域".to_string(),
                    }
                }
            }
            div { class: "card-head", span { class: "card-title", "版式" } }
            div { class: "card-body",
                Choice {
                    label: "对白位置",
                    options: vec!["官方字幕下方".to_string(), "画面顶部".to_string(), "官方字幕上方".to_string()],
                    selected: match settings.subtitle_styles.subtitle_position {
                        SubtitlePosition::Below => 0,
                        SubtitlePosition::Top => 1,
                        SubtitlePosition::AboveOfficial => 2,
                    },
                    hint: "和游戏自带字幕带的关系；改完在预览里立刻能看出来。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.subtitle_styles.subtitle_position = match index {
                            1 => SubtitlePosition::Top,
                            2 => SubtitlePosition::AboveOfficial,
                            _ => SubtitlePosition::Below,
                        };
                    }),
                }
                Choice {
                    label: "歌词位置",
                    options: vec![
                        "跟随布局".to_string(),
                        "靠左".to_string(),
                        "靠右".to_string(),
                        "靠上".to_string(),
                        "靠下".to_string(),
                    ],
                    selected: match settings.subtitle_styles.lyrics_position {
                        LyricsPosition::FollowLayout => 0,
                        LyricsPosition::Left => 1,
                        LyricsPosition::Right => 2,
                        LyricsPosition::Top => 3,
                        LyricsPosition::Bottom => 4,
                    },
                    hint: "「跟随布局」＝用上面拖出来的位置；其余是紧凑排版。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.subtitle_styles.lyrics_position = match index {
                            1 => LyricsPosition::Left,
                            2 => LyricsPosition::Right,
                            3 => LyricsPosition::Top,
                            4 => LyricsPosition::Bottom,
                            _ => LyricsPosition::FollowLayout,
                        };
                    }),
                }
                TextField {
                    label: "歌词字号（未填区域字号时）",
                    narrow: true,
                    value: settings
                        .subtitle_styles
                        .lyrics_size
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                    hint: "留空＝27。区域字号填了就以区域为准。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        let text = value.trim().to_string();
                        s.subtitle_styles.lyrics_size = if text.is_empty() {
                            None
                        } else {
                            text.parse()
                                .ok()
                                .filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v))
                        };
                    }),
                }
            }
            div { class: "card-head", span { class: "card-title", "区域微调" } }
            div { class: "card-body",
                div { class: "tr cols-tune",
                    div { class: "th", "区域" }
                    div { class: "th", "整块缩放" }
                    div { class: "th", "换行宽度" }
                    div { class: "th", "放不下时缩字" }
                }
                for (index, name) in BLOCK_NAMES.iter().enumerate() {
                    {
                        let style = block(&settings.subtitle_styles.blocks, index).clone();
                        let scale = style.scale.map(|v| format!("{v:.2}")).unwrap_or_default();
                        let wrap = style
                            .wrap_width
                            .map(|v| format!("{:.0}", v * 100.0))
                            .unwrap_or_default();
                        rsx! {
                            div { key: "{index}", class: "tr cols-tune",
                                div { class: "area-name", "{name}" }
                                input {
                                    class: "input-num mono",
                                    placeholder: "1.00",
                                    value: "{scale}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        block_mut(&mut s.subtitle_styles.blocks, index).scale = if text.is_empty() {
                                            None
                                        } else {
                                            text.parse().ok().filter(|v: &f64| (0.5..=2.0).contains(v))
                                        };
                                    }),
                                }
                                input {
                                    class: "input-num mono",
                                    placeholder: "默认",
                                    value: "{wrap}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        block_mut(&mut s.subtitle_styles.blocks, index).wrap_width =
                                            if text.is_empty() {
                                                None
                                            } else {
                                                text.parse::<f64>()
                                                    .ok()
                                                    .map(|v| (v / 100.0).round() * 0.05)
                                                    .filter(|v: &f64| (0.3..=1.0).contains(v))
                                            };
                                    }),
                                }
                                label { class: "check",
                                    input {
                                        r#type: "checkbox",
                                        checked: style.fit_text(),
                                        onchange: move |event: FormEvent| {
                                            let on = event.value() == "true";
                                            set(&|s: &mut Settings| {
                                                block_mut(&mut s.subtitle_styles.blocks, index).fit_text = Some(on);
                                            });
                                        },
                                    }
                                    span { "缩" }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "card-note", "缩放 0.50–2.00；换行宽度按百分比填（30–100），只有电台和路人用得上；「缩」＝这一区域放不下时自动缩字，和「配色与字号」页是一个开关。" }
            div { class: "card-head", span { class: "card-title", "布局文件" } }
            div { class: "card-body",
                TextField {
                    label: "自定义布局文件",
                    value: settings
                        .hud_layout_file
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default(),
                    hint: "留空＝不用",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        let trimmed = value.trim();
                        s.hud_layout_file = (!trimmed.is_empty()).then(|| trimmed.into());
                    }),
                }
            }
            div { class: "card-note",
                "填了布局文件只有在「通用」页勾上「使用自定义布局」后才生效；路径要写完整。"
            }
        }
    }
}

/// 画布上一块可拖区域：名字、示例字、当前矩形、是不是正在被拖。
#[derive(Clone)]
struct Pick {
    index: usize,
    name: &'static str,
    /// 画布上要画的文字：就是这一句，按配置的字号、颜色、换行宽度排。
    sample: &'static str,
    rect: [f64; 4],
    active: bool,
    selected: bool,
    /// `620 × 120` 这种读数，跟着拖实时变。
    size_label: String,
    /// 正文 CSS 字号（已经按画布缩放换算成屏幕像素）。
    font: f64,
    line_height: f64,
    color: String,
    spacing: f64,
    /// 警情卡的标题，跟着 `heading_text_size` 走。
    heading: Option<(String, f64)>,
    /// 段名／分组标题，跟着 `prefix_size` 走。
    prefix: Option<(String, f64)>,
}

/// 某个频道自己的样式（`ChannelStyle`），用于「显示方式」那一栏。
fn channel_style(settings: &Settings, channel: Channel) -> &hearclear::ChannelStyle {
    match channel {
        Channel::Radio => &settings.subtitle_styles.radio,
        Channel::Music => &settings.subtitle_styles.music,
        Channel::Npc => &settings.subtitle_styles.npc,
        Channel::Police => &settings.subtitle_styles.police,
    }
}

fn pick_style(rect: [f64; 4]) -> String {
    format!(
        "left: {:.3}%; top: {:.3}%; width: {:.3}%; height: {:.3}%;",
        rect[0] / STAGE_W * 100.0,
        rect[1] / STAGE_H * 100.0,
        rect[2] / STAGE_W * 100.0,
        rect[3] / STAGE_H * 100.0
    )
}

const BLOCK_NAMES: [&str; 5] = [
    "电台 / 播客",
    "音乐 / 歌词",
    "路人 / 对白",
    "警频播报",
    "警情卡",
];

#[component]
fn FontsPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };
    let channels: [(&str, Channel); 4] = [
        ("电台", Channel::Radio),
        ("音乐", Channel::Music),
        ("路人", Channel::Npc),
        ("警频", Channel::Police),
    ];

    rsx! {
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "字体" } }
            div { class: "card-body",
                div { class: "tr cols-font3",
                    div { class: "th", "区域" }
                    div { class: "th", "字体" }
                    div { class: "th", "字间距" }
                }
                for (index, name) in BLOCK_NAMES.iter().enumerate() {
                    {
                        let style = block(&settings.subtitle_styles.blocks, index).clone();
                        rsx! {
                            div { key: "{index}", class: "tr cols-font3",
                                div { class: "area-name", "{name}" }
                                input {
                                    class: "input mono",
                                    value: style.font_family.clone().unwrap_or_else(|| hearclear::AUTO_FONT_FAMILY.to_string()),
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        let style = block_mut(&mut s.subtitle_styles.blocks, index);
                                        style.font_family = if text.is_empty() || text == hearclear::AUTO_FONT_FAMILY {
                                            None
                                        } else {
                                            Some(text)
                                        };
                                    }),
                                }
                                input {
                                    class: "input-num mono",
                                        placeholder: "默认",
                                    value: "{style.letter_spacing}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        if let Ok(number) = event.value().trim().parse::<i32>() {
                                            block_mut(&mut s.subtitle_styles.blocks, index).letter_spacing =
                                                number.clamp(*hearclear::LETTER_SPACING_RANGE.start(), *hearclear::LETTER_SPACING_RANGE.end());
                                        }
                                    }),
                                }
                            }
                        }
                    }
                }
            }
            div { class: "card-note",
                "自动字体按中英文分开选；字间距 −2 到 12 px。"
            }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "字幕同步" } }
            div { class: "card-body",
                for (name, channel) in channels.iter().copied() {
                    {
                        let offset = settings.subtitle_styles.channel(channel).offset_ms;
                        rsx! {
                            div { key: "{name}", class: "field field-wide",
                                span { class: "label", "{name}时间微调" }
                                input {
                                    class: "input mono",
                                    value: "{offset}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        if let Ok(number) = event.value().trim().parse::<i32>() {
                                            let offset = number.clamp(
                                                -hearclear::MAX_SUBTITLE_OFFSET_MS,
                                                hearclear::MAX_SUBTITLE_OFFSET_MS,
                                            );
                                            match channel {
                                                Channel::Radio => s.subtitle_styles.radio.offset_ms = offset,
                                                Channel::Music => s.subtitle_styles.music.offset_ms = offset,
                                                Channel::Npc => s.subtitle_styles.npc.offset_ms = offset,
                                                Channel::Police => s.subtitle_styles.police.offset_ms = offset,
                                            }
                                        }
                                    }),
                                }
                                span { class: "unit", "毫秒" }
                            }
                        }
                    }
                }
                Choice {
                    label: "歌词样式",
                    options: vec!["QQ 式滚动歌词".to_string(), "单行歌词".to_string()],
                    selected: usize::from(settings.subtitle_styles.lyrics_mode == Some(LyricsMode::SingleLine)),
                    hint: "滚动歌词会显示上一句和下一句。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.subtitle_styles.lyrics_mode = Some(if index == 1 {
                            LyricsMode::SingleLine
                        } else {
                            LyricsMode::Scroll
                        });
                    }),
                }
            }
            div { class: "card-note", "字幕同步范围 −5000 到 5000 毫秒。正数提前，负数延后。" }
        }
    }
}

// ─────────────────────────── 配色与字号 ───────────────────────────

/// 带不透明度的 `rgba(...)`；不透明度是 0–100 的百分数。
fn rgba(color: Option<[u8; 3]>, opacity: u8, fallback: [u8; 3]) -> String {
    let [r, g, b] = color.unwrap_or(fallback);
    let alpha = f64::from(opacity.min(100)) / 100.0;
    format!("rgba({r}, {g}, {b}, {alpha:.2})")
}

fn hex(color: Option<[u8; 3]>, fallback: [u8; 3]) -> String {
    let [r, g, b] = color.unwrap_or(fallback);
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    Some([
        u8::from_str_radix(&text[0..2], 16).ok()?,
        u8::from_str_radix(&text[2..4], 16).ok()?,
        u8::from_str_radix(&text[4..6], 16).ok()?,
    ])
}

#[component]
fn ColorsPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };

    rsx! {
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "区域配色与字号" } }
            div { class: "card-body",
                div { class: "tr cols-colors",
                    div { class: "th", "区域" }
                    div { class: "th", "前缀　色 / 不透明 / 字号" }
                    div { class: "th", "正文　色 / 不透明 / 字号" }
                    div { class: "th", "小字" }
                    div { class: "th", "标题" }
                }
                for (index, name) in BLOCK_NAMES.iter().enumerate() {
                    {
                        let style = block(&settings.subtitle_styles.blocks, index).clone();
                        let text_size = style.text_size.map(|v| v.to_string()).unwrap_or_default();
                        let prefix_size = style.paint.prefix_size.map(|v| v.to_string()).unwrap_or_default();
                        let secondary = style.secondary_text_size.map(|v| v.to_string()).unwrap_or_default();
                        let heading = style.heading_text_size.map(|v| v.to_string()).unwrap_or_default();
                        let prefix_opacity = style.paint.prefix.opacity.to_string();
                        let body_opacity = style.paint.body.opacity.to_string();
                        rsx! {
                            div { key: "{index}", class: "tr cols-colors",
                                div { class: "area-name", "{name}" }
                                div { class: "inline",
                                    input {
                                        class: "color-dot",
                                        r#type: "color",
                                        value: hex(style.paint.prefix.color, [234, 208, 154]),
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            if let Some(rgb) = parse_hex(&event.value()) {
                                                block_mut(&mut s.subtitle_styles.blocks, index).paint.prefix.color = Some(rgb);
                                            }
                                        }),
                                    }
                                    input {
                                        class: "input-num mono",
                                        placeholder: "100",
                                        value: "{prefix_opacity}",
                                        title: "不透明度 %",
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            let text = event.value().trim().to_string();
                                            if let Ok(value) = text.parse::<u8>() {
                                                block_mut(&mut s.subtitle_styles.blocks, index).paint.prefix.opacity = value.min(100);
                                            }
                                        }),
                                    }
                                    input {
                                        class: "input-num mono",
                                        placeholder: "默认",
                                        value: "{prefix_size}",
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            let text = event.value().trim().to_string();
                                            block_mut(&mut s.subtitle_styles.blocks, index).paint.prefix_size =
                                                if text.is_empty() { None } else { text.parse().ok().filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v)) };
                                        }),
                                    }
                                }
                                div { class: "inline",
                                    input {
                                        class: "color-dot",
                                        r#type: "color",
                                        value: hex(style.paint.body.color, [234, 208, 154]),
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            if let Some(rgb) = parse_hex(&event.value()) {
                                                block_mut(&mut s.subtitle_styles.blocks, index).paint.body.color = Some(rgb);
                                            }
                                        }),
                                    }
                                    input {
                                        class: "input-num mono",
                                        placeholder: "100",
                                        value: "{body_opacity}",
                                        title: "不透明度 %",
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            let text = event.value().trim().to_string();
                                            if let Ok(value) = text.parse::<u8>() {
                                                block_mut(&mut s.subtitle_styles.blocks, index).paint.body.opacity = value.min(100);
                                            }
                                        }),
                                    }
                                    input {
                                        class: "input-num mono",
                                        placeholder: "默认",
                                        value: "{text_size}",
                                        onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                            let text = event.value().trim().to_string();
                                            block_mut(&mut s.subtitle_styles.blocks, index).text_size =
                                                if text.is_empty() { None } else { text.parse().ok().filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v)) };
                                        }),
                                    }
                                }
                                input {
                                    class: "input-num mono",
                                        placeholder: "默认",
                                    value: "{secondary}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        block_mut(&mut s.subtitle_styles.blocks, index).secondary_text_size =
                                            if text.is_empty() { None } else { text.parse().ok().filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v)) };
                                    }),
                                }
                                input {
                                    class: "input-num mono",
                                        placeholder: "默认",
                                    value: "{heading}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        block_mut(&mut s.subtitle_styles.blocks, index).heading_text_size =
                                            if text.is_empty() { None } else { text.parse().ok().filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v)) };
                                    }),
                                }
                            }
                        }
                    }
                }
            }
            div { class: "card-note",
                "留空＝按正文派生：小字取 2/3，标题取正文字号 × 8/7。填了就以填的为准。"
            }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "排版" } }
            div { class: "card-body",
                Toggle {
                    label: "放不下时自动缩字（全部区域）",
                    on: settings.subtitle_styles.blocks.dialogue.fit_text(),
                    hint: "关掉＝严格按字号，多了换行或分页；五个区域共用这一个开关。",
                    onchange: move |value: bool| set(&|s: &mut Settings| {
                        for style in [
                            &mut s.subtitle_styles.blocks.dialogue,
                            &mut s.subtitle_styles.blocks.npc,
                            &mut s.subtitle_styles.blocks.lyrics,
                            &mut s.subtitle_styles.blocks.police_radio,
                            &mut s.subtitle_styles.blocks.police_status,
                        ] {
                            style.fit_text = Some(value);
                        }
                    }),
                }
            }
        }
    }
}

// ─────────────────────────── 警频与警情 ───────────────────────────

#[component]
fn PolicePage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let set = move |edit: &dyn Fn(&mut Settings)| {
        let mut draft = app.draft;
        draft.with_mut(|value| edit(value));
    };
    let styles = &settings.subtitle_styles;

    rsx! {
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "警频播报" } }
            div { class: "card-body",
                Choice {
                    label: "显示方式",
                    options: vec![
                        "播报与警情卡".to_string(),
                        "只有播报".to_string(),
                        "只有警情卡".to_string(),
                    ],
                    selected: match styles.police_display {
                        PoliceDisplay::RadioAndCard => 0,
                        PoliceDisplay::RadioOnly => 1,
                        PoliceDisplay::CardOnly => 2,
                    },
                    hint: "警情卡关掉后，卡片上的字一个都不画。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.subtitle_styles.police_display = match index {
                            1 => PoliceDisplay::RadioOnly,
                            2 => PoliceDisplay::CardOnly,
                            _ => PoliceDisplay::RadioAndCard,
                        };
                    }),
                }
                Choice {
                    label: "多条模式",
                    options: vec!["最近几条".to_string(), "只有最新".to_string()],
                    selected: usize::from(styles.police_feed == PoliceFeedMode::Latest),
                    hint: "最近几条按时间排，最新的在最下面。",
                    onchange: move |index: usize| set(&|s: &mut Settings| {
                        s.subtitle_styles.police_feed = if index == 1 {
                            PoliceFeedMode::Latest
                        } else {
                            PoliceFeedMode::Recent
                        };
                    }),
                }
                TextField {
                    label: "显示条数",
                    narrow: true,
                    value: format!("{}", styles.recent_police_lines()),
                    hint: "2–12 条。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        if let Ok(number) = value.trim().parse::<u8>() {
                            s.subtitle_styles.police_recent_lines =
                                Some(number.clamp(2, hearclear::MAX_POLICE_RECENT_LINES));
                        }
                    }),
                }
            }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "警情卡" } }
            div { class: "card-body",
                TextField {
                    label: "翻页时长",
                    narrow: true,
                    value: format!("{}", styles.police_idle_seconds()),
                    hint: "10–90 秒。这条案卷停多久后翻到下一页。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        if let Ok(number) = value.trim().parse::<u8>() {
                            s.subtitle_styles.police_idle_seconds = Some(
                                number.clamp(
                                    *hearclear::POLICE_IDLE_SECONDS_RANGE.start(),
                                    *hearclear::POLICE_IDLE_SECONDS_RANGE.end(),
                                ),
                            );
                        }
                    }),
                }
                TextField {
                    label: "整卡缩放",
                    narrow: true,
                    value: format!("{}", styles.police_card_scale()),
                    hint: "30–250%。字号填过就不起作用，只影响没填字号的区域。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        if let Ok(number) = value.trim().parse::<u8>() {
                            s.subtitle_styles.police_card_scale = Some(
                                number.clamp(
                                    *hearclear::POLICE_CARD_SCALE_RANGE.start(),
                                    *hearclear::POLICE_CARD_SCALE_RANGE.end(),
                                ),
                            );
                        }
                    }),
                }
            }
            div { class: "card-note",
                "卡片上每一处字都有入口：标题、段名、正文、年龄列，分别在「配色与字号」页。"
            }
        }
    }
}

// ─────────────────────────── 资源下载 ───────────────────────────

fn installed(root: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root.join(".hearclear-libraries")) else {
        return found;
    };
    for entry in entries.flatten() {
        let library = entry.path();
        let Ok(versions) = std::fs::read_dir(&library) else {
            continue;
        };
        for version in versions.flatten() {
            let manifest = version.path().join("resources.json");
            if !manifest.is_file() {
                continue;
            }
            let name = library
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            found.push((name, version.file_name().to_string_lossy().to_string()));
        }
    }
    found.sort();
    found
}

#[component]
fn DownloadsPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let directory = config_dir();
    let root = settings.resource_root(&directory);
    let cache = download_cache();

    let mut libraries = use_signal(|| installed(&root));
    let mut catalog = use_signal(|| None::<Catalog>);
    let mut lines = use_signal(Vec::<jobs::Line>::new);
    let mut busy = use_signal(|| false);

    // 后台线程不碰信号，只往信箱里写字；这里每 250 ms 取一次。
    let watch = root.clone();
    use_future(move || {
        let watch = watch.clone();
        async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let fresh = jobs::drain();
                let mut ended = false;
                if !fresh.is_empty() {
                    ended = fresh.iter().any(|line| line.done);
                    let mut current = lines.write();
                    current.extend(fresh);
                    if current.len() > 300 {
                        let cut = current.len() - 300;
                        current.drain(0..cut);
                    }
                }
                if let Some(found) = jobs::take_catalog() {
                    catalog.set(Some(found));
                }
                if ended {
                    busy.set(false);
                    libraries.set(installed(&watch));
                }
            }
        }
    });

    // 路径存进信号：信号可以随便复制，闭包就能安全地进 rsx。
    let cache_sig = use_signal(|| cache.clone());
    let root_sig = use_signal(|| root.clone());

    let rows: Vec<(Pack, Option<hearclear::release_catalog::Download>)> = (0..Pack::ALL.len())
        .map(|index| {
            let pack = Pack::ALL[index];
            let item = catalog
                .read()
                .as_ref()
                .and_then(|found| found.get(pack).cloned());
            (pack, item)
        })
        .collect();
    let upgrade = catalog
        .read()
        .as_ref()
        .and_then(|found| found.upgrade.clone());
    let newest = catalog
        .read()
        .as_ref()
        .map(|found| found.newest.to_string());
    let open_root = root.clone();
    // 增量包装过没有：标记文件 + 现在装的警频版本一起看。
    let police_installed =
        hearclear::database_version::installed_version(&root, hearclear::radio::Channel::Police)
            .ok()
            .flatten();
    let applied = upgrade
        .as_ref()
        .and_then(|item| hearclear::install::upgrade_applied(&cache, &item.filename));
    let upgrade_state = hearclear::install::upgrade_state(police_installed, applied);

    rsx! {
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "字幕库" }
                if let Some(newest) = newest {
                    span { class: "badge accent", "上游最新 {newest}" }
                }
                span { class: "spacer" }
                button {
                    class: "btn",
                    disabled: busy(),
                    onclick: move |_| click_catalog(busy, cache_sig.read().clone()),
                    if busy() { "读取中…" } else { "检查更新源" }
                }
            }
            div { class: "card-body",
                if rows.iter().all(|(_, item)| item.is_none()) {
                    div { class: "empty", "还没读到上游目录。点右上角「检查更新源」。" }
                }
                div { class: "pack-grid",
                    for (pack, item) in rows {
                        div { key: "{pack.label()}", class: "pack",
                            div { class: "pack-top",
                                span { class: "pack-name", "{pack.label()}" }
                                if let Some(item) = item.clone() {
                                    span { class: "badge", "{item.version}" }
                                }
                            }
                            div { class: "pack-size",
                                {match &item {
                                    Some(item) => format!("{} · {}", human_size(item.size), item.filename),
                                    None => "还没有目录".to_string(),
                                }}
                            }
                            div { class: "pack-foot",
                                button {
                                    class: "btn btn-sm btn-primary",
                                    disabled: busy() || item.is_none(),
                                    onclick: move |_| {
                                        click_install(pack, catalog, busy, cache_sig.read().clone(), root_sig.read().clone())
                                    },
                                    "安装"
                                }
                            }
                        }
                    }
                }
                div { class: "pack pack-wide",
                    div { class: "pack-top",
                        span { class: "pack-name", "增量更新包" }
                        if let Some(item) = upgrade.clone() {
                            span { class: "badge", {human_size(item.size)} }
                        }
                        if let hearclear::install::UpgradeState::Applied(version) = upgrade_state {
                            span { class: "badge ok", "已应用 · 警频 {version}" }
                        }
                    }
                    div { class: "pack-size",
                        {match &upgrade {
                            Some(item) => item.filename.clone(),
                            None => "还没有增量包".to_string(),
                        }}
                    }
                    div { class: "pack-foot",
                        button {
                            class: "btn btn-sm",
                            disabled: busy()
                                || upgrade.is_none()
                                || matches!(upgrade_state, hearclear::install::UpgradeState::Applied(_)),
                            onclick: move |_| {
                                click_upgrade(catalog, busy, cache_sig.read().clone(), directory.clone())
                            },
                            "应用"
                        }
                    }
                }
            }
            div { class: "card-note",
                "增量包只改警频库的那几个文件，装之前要先有 2026.12.7 的整包。"
            }
        }
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "资源安装目录" }
                span { class: "spacer" }
                {
                    let cache_all = cache_sig.read().clone();
                    let root_all = directory.clone();
                    rsx! {
                        button {
                            class: "btn btn-sm",
                            disabled: busy(),
                            onclick: move |_| click_install_all(catalog, busy, cache_all.clone(), root_all.clone()),
                            "安装全部缺失"
                        }
                    }
                }
                button {
                    class: "btn btn-sm",
                    onclick: move |_| {
                        let path = open_root.clone();
                        let program = if cfg!(windows) {
                            "explorer"
                        } else if cfg!(target_os = "macos") {
                            "open"
                        } else {
                            "xdg-open"
                        };
                        let _ = std::process::Command::new(program).arg(&path).spawn();
                    },
                    "在文件管理器里打开"
                }
            }
            div { class: "card-body",
                div { class: "mono path-line", "{root.display()}" }
                if libraries.read().is_empty() {
                    div { class: "empty", "这里还没装字幕库。" }
                } else {
                    for (name, version) in libraries.read().iter() {
                        div { key: "{name}-{version}", class: "installed-row",
                            div { class: "area-name", "{name}" }
                            div { class: "mono", "{version}" }
                            div { class: "badge ok", "已安装" }
                        }
                    }
                }
            }
            div { class: "card-note", "每个版本一个目录，装在 .hearclear-libraries 下。" }
        }
        if !lines.read().is_empty() {
            div { class: "card",
                div { class: "card-head", span { class: "card-title", "进度" } }
                div { class: "card-body log",
                    for (index, line) in lines.read().iter().enumerate() {
                        div {
                            key: "{index}",
                            class: if line.failed { "status bad" } else if line.done { "status ok" } else { "status" },
                            "{line.text}"
                        }
                    }
                }
            }
        }
    }
}

/// 「检查更新源」：后台读目录，界面下一拍从信箱里取走。
fn click_catalog(mut busy: Signal<bool>, cache: PathBuf) {
    if busy() {
        return;
    }
    busy.set(true);
    jobs::push("正在读取上游目录…".to_owned());
    spawn_catalog_check(cache);
}

/// 装一个库。
fn click_install(
    pack: Pack,
    catalog: Signal<Option<Catalog>>,
    mut busy: Signal<bool>,
    cache: PathBuf,
    root: PathBuf,
) {
    if busy() {
        return;
    }
    let item = catalog
        .read()
        .as_ref()
        .and_then(|found| found.get(pack).cloned());
    let Some(item) = item else {
        jobs::push(format!(
            "{}：还没有目录，先点「检查更新源」。",
            pack.label()
        ));
        return;
    };
    busy.set(true);
    spawn_install(pack, item, cache, root);
}

/// 一次把缺的库按顺序装上：小的先来，警频最后（它最大）。
///
/// 装过的库 `fetch` 自己会说「已安装」并跳过，所以这里不用先判断。
fn click_install_all(
    catalog: Signal<Option<Catalog>>,
    mut busy: Signal<bool>,
    cache: PathBuf,
    root: PathBuf,
) {
    if busy() {
        return;
    }
    let items: Vec<(Pack, hearclear::release_catalog::Download)> = catalog
        .read()
        .as_ref()
        .map(|found| {
            Pack::ALL
                .into_iter()
                .filter_map(|pack| found.get(pack).cloned().map(|item| (pack, item)))
                .collect()
        })
        .unwrap_or_default();
    if items.is_empty() {
        jobs::push("还没有目录，先点「检查更新源」。".to_owned());
        return;
    }
    busy.set(true);
    #[cfg(windows)]
    {
        std::thread::spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let note = |message: String| jobs::push(message);
            let mut failed = 0;
            for (pack, item) in items {
                note(format!("开始安装{} {}…", pack.label(), item.version));
                if let Err(error) =
                    hearclear::install::fetch(pack, &item, &cache, &root, &cancel, &note)
                {
                    failed += 1;
                    note(format!("{}：安装失败 —— {error}", pack.label()));
                }
            }
            if failed == 0 {
                jobs::done(
                    "全部库都装好了，游戏里关掉再打开对应频道即可。".to_owned(),
                    false,
                );
            } else {
                jobs::done(format!("有 {failed} 个库没装好，看上面的提示。"), true);
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (items, cache, root);
        jobs::done("下载与安装只在 Windows 版里做。".to_owned(), true);
    }
}

/// 应用增量更新包。
fn click_upgrade(
    catalog: Signal<Option<Catalog>>,
    mut busy: Signal<bool>,
    cache: PathBuf,
    mods: PathBuf,
) {
    if busy() {
        return;
    }
    let upgrade = catalog
        .read()
        .as_ref()
        .and_then(|found| found.upgrade.clone());
    let Some(upgrade) = upgrade else {
        jobs::push("还没有可用的增量包。".to_owned());
        return;
    };
    busy.set(true);
    spawn_upgrade(upgrade, cache, mods);
}

/// 后台读上游目录。目录本身放信箱里，界面下一拍取走。
fn spawn_catalog_check(cache: PathBuf) {
    std::thread::spawn(move || {
        let found = catalog_now(&cache);
        match found {
            Some(found) => {
                let newest = found.newest.to_string();
                let cached = found.cached;
                let note = found.status.clone().unwrap_or_default();
                jobs::set_catalog(found);
                let tail = if cached {
                    "（用的是上次记下的那份）"
                } else {
                    ""
                };
                jobs::done(format!("目录已读到：最新 {newest}{tail}。{note}"), false);
            }
            None => jobs::done("下载与安装只在 Windows 版里做。".to_owned(), true),
        }
    });
}

#[cfg(windows)]
fn catalog_now(cache: &Path) -> Option<Catalog> {
    Some(hearclear::release_catalog::check_catalog(Some(cache)))
}

#[cfg(not(windows))]
fn catalog_now(_cache: &Path) -> Option<Catalog> {
    None
}

/// 装一个库：下载、校验、解包、重建索引都在这里发生。
#[cfg(windows)]
fn spawn_install(
    pack: Pack,
    item: hearclear::release_catalog::Download,
    cache: PathBuf,
    root: PathBuf,
) {
    jobs::push(format!("开始安装{} {}…", pack.label(), item.version));
    std::thread::spawn(move || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let note = |message: String| jobs::push(message);
        match hearclear::install::fetch(pack, &item, &cache, &root, &cancel, &note)
            .map_err(|error| error.to_string())
        {
            Ok(message) => jobs::done(message, false),
            Err(error) => jobs::done(format!("{}：{error}", pack.label()), true),
        }
    });
}

#[cfg(not(windows))]
fn spawn_install(
    pack: Pack,
    _item: hearclear::release_catalog::Download,
    _cache: PathBuf,
    _root: PathBuf,
) {
    jobs::done(
        format!("{}：只有 Windows 版能安装资源包。", pack.label()),
        true,
    );
}

/// 应用增量更新包：只改警频库的几个文件，底库必须是它认得的那一版。
#[cfg(windows)]
fn spawn_upgrade(upgrade: hearclear::release_catalog::Upgrade, cache: PathBuf, mods: PathBuf) {
    jobs::push("开始应用增量更新包…".to_owned());
    std::thread::spawn(move || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let note = |message: String| jobs::push(message);
        match hearclear::install::fetch_upgrade(&upgrade, &cache, &mods, &cancel, &note)
            .map_err(|error| error.to_string())
        {
            Ok(message) => jobs::done(message, false),
            Err(error) => jobs::done(format!("增量更新包：{error}"), true),
        }
    });
}

#[cfg(not(windows))]
fn spawn_upgrade(_upgrade: hearclear::release_catalog::Upgrade, _cache: PathBuf, _mods: PathBuf) {
    jobs::done("增量更新包：只有 Windows 版能安装资源包。".to_owned(), true);
}

/// 下载缓存：和安装器一样放在本地应用数据里，不往 GameSub 里塞 zip。
fn download_cache() -> PathBuf {
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("HearClear").join("downloads");
    }
    std::env::temp_dir().join("hearclear-downloads")
}

/// 程序自己所在的目录：更新包就展开在这里。
fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 放 `hearclear.json` 的那个目录（安装器里叫 mods 目录）。
fn config_dir() -> PathBuf {
    config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 体积按二进制单位显示，和下载页、安装器里的数字一致。
fn human_size(size: Option<u64>) -> String {
    match size {
        Some(size) if size >= 1 << 30 => format!("{:.2} GB", size as f64 / (1u64 << 30) as f64),
        Some(size) => format!("{:.1} MB", size as f64 / (1u64 << 20) as f64),
        None => "—".into(),
    }
}

// ─────────────────────────── 关于 ───────────────────────────

#[component]
fn AboutPage() -> Element {
    let mut status = use_signal(|| None::<(bool, String)>);
    let mut checking = use_signal(|| false);
    let mut newer = use_signal(|| None::<String>);

    // 更新是后台线程干的，它也往同一个信箱里写字；这里把最后一行搬到状态栏。
    use_future(move || async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let fresh = jobs::drain();
            if let Some(last) = fresh.into_iter().last() {
                checking.set(!last.done);
                status.set(Some((!last.failed, last.text)));
            }
        }
    });

    rsx! {
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "版本" } }
            div { class: "card-body",
                div { class: "tr cols-about",
                    div { class: "area-name", "HearClear" }
                    div { class: "mono", "v{hearclear::VERSION}" }
                }
                div { class: "tr cols-about",
                    div { class: "area-name", "内置语音库" }
                    div { class: "mono", "{hearclear::database_version::BUNDLED_VERSION}" }
                }
                div { class: "tr cols-about",
                    div { class: "area-name", "这份界面" }
                    div { class: "mono", "Dioxus + 系统 WebView" }
                }
            }
            div { class: "card-note",
                "这个窗口读写的配置就是 hearclear.json，与 HUD 用的同一份。"
            }
        }
        div { class: "card",
            div { class: "card-head", span { class: "card-title", "更新" } }
            div { class: "card-body",
                div { class: "inline",
                    button {
                        class: "btn",
                        disabled: checking(),
                        onclick: move |_| {
                            checking.set(true);
                            newer.set(None);
                            status.set(Some((true, "正在连接更新源…".into())));
                            spawn(async move {
                                let outcome = check_update();
                                checking.set(false);
                                status.set(Some(match outcome {
                                    Ok(Some(version)) => {
                                        newer.set(Some(version.clone()));
                                        (true, format!("有新版本 v{version}。"))
                                    }
                                    Ok(None) => (true, "已经是最新版本。".into()),
                                    Err(error) => (false, error),
                                }));
                            });
                        },
                        if checking() { "检查中…" } else { "检查新版本" }
                    }
                    if newer().is_some() {
                        button {
                            class: "btn btn-primary",
                            disabled: checking(),
                            onclick: move |_| {
                                checking.set(true);
                                status.set(Some((true, "正在下载更新包…".into())));
                                let dir = exe_dir();
                                std::thread::spawn(move || {
                                    match install_update(&dir) {
                                        Ok(version) => {
                                            jobs::done(
                                                format!("v{version} 已展开，正在关闭并替换…"),
                                                false,
                                            );
                                            replace_and_restart(&dir);
                                        }
                                        Err(error) => {
                                            jobs::done(format!("更新失败：{error}"), true);
                                        }
                                    }
                                });
                            },
                            "下载并安装"
                        }
                    }
                    if let Some((ok, text)) = status.read().clone() {
                        span { class: if ok { "status ok" } else { "status bad" }, "{text}" }
                    }
                }
            }
            div { class: "card-note",
                "更新包从 https://github.com/mpegavi/hearclear-updates 取，装完自动重启。"
            }
        }
    }
}

/// 下载并展开更新包，返回新版本号。
#[cfg(windows)]
fn install_update(exe_dir: &Path) -> Result<String, String> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    hearclear::app_update::check_and_prepare(exe_dir, &cancel, &|message| jobs::push(message))
}

#[cfg(not(windows))]
fn install_update(_exe_dir: &Path) -> Result<String, String> {
    Err("只有 Windows 版能自己替换程序文件。".to_owned())
}

/// 起那个隐藏的替换脚本，然后关掉自己——脚本要等本进程退出才动文件。
#[cfg(windows)]
fn replace_and_restart(exe_dir: &Path) {
    use std::os::windows::process::CommandExt;
    let script = exe_dir.join("apply-hearclear-update.cmd");
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", &script.to_string_lossy()])
        .creation_flags(0x0800_0000)
        .spawn();
    std::process::exit(0);
}

#[cfg(not(windows))]
fn replace_and_restart(_exe_dir: &Path) {}

fn check_update() -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        return hearclear::app_update::check().map(|found| found.map(|manifest| manifest.version));
    }
    #[cfg(not(windows))]
    {
        let output = std::process::Command::new("curl")
            .args([
                "--disable",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--connect-timeout",
                "15",
                "--max-time",
                "40",
                "https://raw.githubusercontent.com/mpegavi/hearclear-updates/main/version.json",
            ])
            .output()
            .map_err(|error| format!("curl 起不来：{error}"))?;
        if !output.status.success() {
            return Err("连不上更新源，稍后再试。".into());
        }
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let manifest = hearclear::release_feed::parse_manifest(&text)
            .ok_or_else(|| "更新源返回的内容不认识。".to_string())?;
        if is_newer(&manifest.version, hearclear::VERSION) {
            Ok(Some(manifest.version))
        } else {
            Ok(None)
        }
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn is_newer(remote: &str, local: &str) -> bool {
    let parse = |text: &str| -> Vec<u32> {
        text.split(['.', '-', '+'])
            .filter_map(|part| part.parse::<u32>().ok())
            .collect()
    };
    let (remote, local) = (parse(remote), parse(local));
    for index in 0..remote.len().max(local.len()) {
        let a = remote.get(index).copied().unwrap_or(0);
        let b = local.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

// ─────────────────────────── 小组件 ───────────────────────────

#[component]
fn TextField(
    label: String,
    value: String,
    #[props(default)] hint: String,
    /// 纯数字的字段用窄格右对齐，别占满整列。
    #[props(default)]
    narrow: bool,
    onchange: EventHandler<String>,
) -> Element {
    rsx! {
        label { class: "field",
            span { class: "label", "{label}" }
            input {
                class: if narrow { "input input-tight" } else { "input" },
                value: "{value}",
                onchange: move |event: FormEvent| onchange.call(event.value()),
            }
            span { class: "unit", "{hint}" }
        }
    }
}

/// 把按下的键翻成 `Hotkey` 认的写法：字母、数字或 F1–F24，前面按住的修饰键。
///
/// 用物理键位（`code`）而不是字符：Shift+1 打出来是 `!`，但这里要的是 `Ctrl+Shift+1`。
fn hotkey_text(event: &KeyboardEvent) -> Option<String> {
    let modifiers = event.modifiers();
    hotkey_from(
        &format!("{:?}", event.code()),
        modifiers.ctrl(),
        modifiers.alt(),
        modifiers.shift(),
    )
}

/// `hotkey_text` 的纯函数部分：物理键位 + 修饰键 → `Ctrl+Shift+1` 这种写法。
fn hotkey_from(code: &str, ctrl: bool, alt: bool, shift: bool) -> Option<String> {
    let primary = if let Some(letter) = code.strip_prefix("Key") {
        letter.to_string()
    } else if let Some(digit) = code.strip_prefix("Digit") {
        digit.to_string()
    } else if let Some(digits) = code.strip_prefix('F') {
        let number: u16 = digits.parse().ok()?;
        if !(1..=24).contains(&number) {
            return None;
        }
        code.to_string()
    } else {
        return None;
    };

    let mut parts: Vec<&str> = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    parts.push(primary.as_str());
    Some(parts.join("+"))
}

/// 按下组合键就记下来的输入框（`field` 行里的那种，带标签和提示）。
#[component]
fn HotkeyField(
    label: String,
    value: String,
    #[props(default)] hint: String,
    onchange: EventHandler<String>,
) -> Element {
    rsx! {
        div { class: "field",
            span { class: "label", "{label}" }
            KeyInput { value: value.clone(), onchange }
            div { class: "unit",
                span { "{hint}" }
                if !value.is_empty() {
                    span { class: "keys",
                        for (index, key) in value.split('+').enumerate() {
                            span { key: "{index}", class: "kbd", "{key}" }
                        }
                    }
                }
            }
        }
    }
}

/// 只负责录制的输入框本体：点进去、按键、记下来，Esc/退格清空。
#[component]
fn KeyInput(value: String, onchange: EventHandler<String>) -> Element {
    rsx! {
        input {
            class: "input mono",
            readonly: true,
            value: "{value}",
            placeholder: "点这里再按组合键",
            onkeydown: move |event: KeyboardEvent| {
                event.prevent_default();
                let code = format!("{:?}", event.code());
                if code == "Escape" || code == "Backspace" {
                    onchange.call(String::new());
                    return;
                }
                if let Some(text) = hotkey_text(&event) {
                    onchange.call(text);
                }
            },
        }
    }
}

#[component]
fn Toggle(
    label: String,
    on: bool,
    #[props(default)] hint: String,
    onchange: EventHandler<bool>,
) -> Element {
    rsx! {
        div { class: "field",
            span { class: "label", "{label}" }
            div { class: "inline",
                span {
                    class: if on { "switch on" } else { "switch" },
                    onclick: move |_| onchange.call(!on),
                }
                span { class: "sub", "{hint}" }
            }
        }
    }
}

#[component]
fn Choice(
    label: String,
    options: Vec<String>,
    selected: usize,
    #[props(default)] hint: String,
    onchange: EventHandler<usize>,
) -> Element {
    rsx! {
        label { class: "field",
            span { class: "label", "{label}" }
            select {
                class: "select",
                value: "{selected}",
                onchange: move |event: FormEvent| {
                    if let Ok(index) = event.value().parse::<usize>() {
                        onchange.call(index);
                    }
                },
                for (index, option) in options.iter().enumerate() {
                    option { key: "{index}", value: "{index}", "{option}" }
                }
            }
            span { class: "unit", "{hint}" }
        }
    }
}

// ─────────────────────────── 测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// 拖动只改位置：贴 4 px 网格，走到边上被夹住，尺寸不动。
    #[test]
    fn dragging_moves_on_the_grid_without_leaving_the_frame() {
        let origin = [640.0, 660.0, 760.0, 120.0];
        assert_eq!(
            resolve_drag(Gesture::Move, origin, 13.0, -7.0),
            [652.0, 652.0, 760.0, 120.0]
        );
        assert_eq!(
            resolve_drag(Gesture::Move, origin, 9000.0, 9000.0),
            [STAGE_W - 760.0, STAGE_H - 120.0, 760.0, 120.0]
        );
        assert_eq!(
            resolve_drag(Gesture::Move, origin, -9000.0, -9000.0),
            [0.0, 0.0, 760.0, 120.0]
        );
    }

    /// 拉一条边只动这条边：对面那条边原地不动，最窄 80、最矮 40。
    #[test]
    fn resizing_moves_only_the_edge_being_dragged() {
        let origin = [640.0, 660.0, 760.0, 120.0];
        let left = Gesture::Resize {
            left: true,
            right: false,
            top: false,
            bottom: false,
        };
        // 左边往右拉 60：右边缘还是 1400。
        assert_eq!(
            resolve_drag(left, origin, 60.0, 0.0),
            [700.0, 660.0, 700.0, 120.0]
        );
        // 拉到超过最小宽度：停在 80 宽。
        assert_eq!(
            resolve_drag(left, origin, 5000.0, 0.0),
            [1320.0, 660.0, 80.0, 120.0]
        );
        let se = Gesture::Resize {
            left: false,
            right: true,
            top: false,
            bottom: true,
        };
        // 右下角往外拉：左上角不动，宽高按 4 px 取整。
        assert_eq!(
            resolve_drag(se, origin, 44.0, 22.0),
            [640.0, 660.0, 804.0, 144.0]
        );
        // 上边往上拉：下边缘不动。
        let top = Gesture::Resize {
            left: false,
            right: false,
            top: true,
            bottom: false,
        };
        assert_eq!(
            resolve_drag(top, origin, 0.0, -40.0),
            [640.0, 620.0, 760.0, 160.0]
        );
    }

    /// 界面改的东西必须和 HUD 读到的是同一份：同一个结构体、同一个文件、同一套校验。
    #[test]
    fn the_window_edits_the_same_file_the_hud_reads() {
        let dir = std::env::temp_dir().join(format!("hearclear-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("hearclear.json");

        let mut settings = Settings::default();
        settings.language = "zh-Hant".into();
        settings
            .subtitle_styles
            .blocks
            .police_status
            .heading_text_size = Some(72);
        settings.subtitle_styles.blocks.dialogue.position = Some(hearclear::HudPosition {
            x: 240.0 / 1920.0,
            y: 660.0 / 1080.0,
        });
        settings.save(&path).expect("save");

        let read = Settings::read(&path).expect("read");
        assert_eq!(read.language, "zh-Hant");
        assert_eq!(
            read.subtitle_styles.blocks.police_status.heading_text_size,
            Some(72)
        );
        assert_eq!(
            read.subtitle_styles.blocks.dialogue.position,
            Some(hearclear::HudPosition {
                x: 240.0 / 1920.0,
                y: 660.0 / 1080.0
            })
        );

        // 录制框：物理键位 + 修饰键 → hotkey 认的写法。
        assert_eq!(
            hotkey_from("KeyU", true, false, true).as_deref(),
            Some("Ctrl+Shift+U")
        );
        assert_eq!(
            hotkey_from("Digit1", true, false, true).as_deref(),
            Some("Ctrl+Shift+1")
        );
        assert_eq!(
            hotkey_from("F10", true, false, true).as_deref(),
            Some("Ctrl+Shift+F10")
        );
        assert_eq!(hotkey_from("F25", true, false, false), None);
        assert_eq!(hotkey_from("Space", true, false, false), None);
        assert_eq!(hotkey_from("Escape", true, false, false), None);
        // 录出来的字串必须能被热键解析器原样吃下去。
        for code in ["KeyA", "Digit7", "F3"] {
            let text = hotkey_from(code, true, true, true).unwrap();
            assert!(text.parse::<hearclear::hotkey::Hotkey>().is_ok(), "{text}");
        }

        // 越界值被同一套 validate 拦住，不会写坏配置。
        let mut broken = read.clone();
        broken.text_size = MAX_FONT_SIZE + 1;
        assert!(broken.validate().is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_version_compares_the_way_a_user_expects() {
        assert!(is_newer("2.2.24", "2.2.23"));
        assert!(is_newer("2.3.0", "2.2.99"));
        assert!(!is_newer("2.2.23", "2.2.23"));
        assert!(!is_newer("2.2.22", "2.2.23"));
        assert!(is_newer("2.2.23", "2.2"));
    }

    #[test]
    fn a_colour_survives_the_round_trip_through_the_picker() {
        assert_eq!(hex(Some([0xEA, 0xD0, 0x9A]), [0, 0, 0]), "#EAD09A");
        assert_eq!(parse_hex("#EAD09A"), Some([0xEA, 0xD0, 0x9A]));
        assert_eq!(parse_hex("ead09a"), Some([0xEA, 0xD0, 0x9A]));
        assert_eq!(parse_hex("#EAD0"), None);
        assert_eq!(hex(None, [1, 2, 3]), "#010203");
    }

    /// 每个区域在配置里没写位置时都要有默认矩形，否则预览画不出来。
    #[test]
    fn every_area_has_a_default_rect_inside_the_stage() {
        let defaults = BlockStyles::default();
        for (index, area) in AREAS.iter().enumerate() {
            let style = block(&defaults, index);
            assert!(style.position.is_none(), "{index} 不该自带位置");
            let [x, y, w, h] = area.rect;
            assert!(x + w <= STAGE_W, "{index} 超出右边界");
            assert!(y + h <= STAGE_H, "{index} 超出下边界");
            assert!(w > 0.0 && h > 0.0);
        }
    }
}
