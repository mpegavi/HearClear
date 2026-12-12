//! HearClear 设置界面（Dioxus desktop）。
//!
//! 这里没有另起一套配置模型：整份界面读写的是 `hearclear::Settings`，
//! 也就是 `hearclear.json` 本身，校验走同一个 `Settings::validate`。
//! 换句话说，这个窗口里改的每一项，HUD 装进去以后读到的就是它。

// 发布版不要牵着黑框控制台窗口跑。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use dioxus::prelude::*;
use hearclear::radio::Channel;
use hearclear::{
    BlockStyle, BlockStyles, Display, LyricsMode, NpcMode, PoliceDisplay, PoliceFeedMode, Settings,
    MAX_FONT_SIZE, MIN_FONT_SIZE,
};
use std::path::{Path, PathBuf};

const CSS: &str = concat!(
    include_str!("../../../../design/hearclear-settings/tokens.css"),
    "\n",
    include_str!("../../../../design/hearclear-settings/app.css"),
    "\n",
    include_str!("ui.css")
);

/// 画布设计尺寸。HUD 的位置和尺寸都以这一个坐标系为准。
const STAGE_W: f64 = 1920.0;
const STAGE_H: f64 = 1080.0;
/// 预览画布在窗口里的实际宽度（px）。拖动时用它把鼠标位移换算回设计尺寸。
const STAGE_CSS_W: f64 = 880.0;

// ─────────────────────────── 入口 ───────────────────────────

fn main() {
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
}

#[derive(Clone, Copy)]
struct Drag {
    module: usize,
    start: (f64, f64),
    origin: (f64, f64),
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

#[component]
fn SettingsApp() -> Element {
    let path = config_path();
    let loaded = Settings::read(&path).unwrap_or_default();
    let app = use_context_provider(|| App {
        draft: Signal::new(loaded.clone()),
        original: Signal::new(loaded),
        page: Signal::new(Page::General),
        status: Signal::new(None),
        drag: Signal::new(None),
    });

    let page = *app.page.read();
    let dirty = app.dirty();

    rsx! {
        document::Title { "HearClear 设置" }
        style { dangerous_inner_html: "{CSS}" }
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
                    for (group, pages) in Page::GROUPS {
                        div { class: "rail-section", "{group}" }
                        for item in pages.iter().copied() {
                            div {
                                class: if item == page { "nav-item is-active" } else { "nav-item" },
                                onclick: move |_| {
                                    let mut page = app.page;
                                    page.set(item);
                                },
                                span { class: "dot" }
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
                TextField {
                    label: "GameSub 目录",
                    value: settings.resource_dir.display().to_string(),
                    hint: "游戏 mods 下的 GameSub；字幕库装在这里。",
                    onchange: move |value: String| set(&|s: &mut Settings| s.resource_dir = value.clone().into()),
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
                TextField {
                    label: "打开设置",
                    value: hotkey(&settings.settings_hotkey),
                    hint: "点击输入框后按组合键记下来；退格清空。",
                    onchange: move |value: String| set(&|s: &mut Settings| {
                        s.settings_hotkey = value.parse().ok();
                    }),
                }
                TextField {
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
                    label: "底部留白",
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
                        input {
                            class: "input mono btn-sm",
                            value: hotkeys[index].as_ref().map(|h| h.to_string()).unwrap_or_default(),
                            onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                let mut list = s.channel_hotkeys.unwrap_or([None; 4]);
                                list[index] = event.value().parse().ok();
                                s.channel_hotkeys = Some(list);
                            }),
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
        sample: "对白两行预览…",
        rect: [200.0, 630.0, 620.0, 120.0],
    },
    Area {
        name: "音乐 / 歌词",
        sample: "扫亮中的这一句",
        rect: [1080.0, 700.0, 620.0, 100.0],
    },
    Area {
        name: "路人 / 对白",
        sample: "随机路人说的话",
        rect: [380.0, 470.0, 620.0, 90.0],
    },
    Area {
        name: "警频播报",
        sample: "10-4 已收到，正在前往",
        rect: [1240.0, 170.0, 520.0, 140.0],
    },
    Area {
        name: "警情卡",
        sample: "02:14 持械抢劫",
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

/// 按下：记住起点与原点。
fn drag_from(app: App, module: usize, rect: [f64; 4], event: PointerEvent) {
    let point = event.data().client_coordinates();
    let mut drag = app.drag;
    drag.set(Some(Drag {
        module,
        start: (point.x, point.y),
        origin: (rect[0], rect[1]),
    }));
}

/// 拖动：把鼠标位移换算回 1920×1080 的像素，再折成 hears.json 里存的画面比例。
fn drag_to(app: App, event: PointerEvent) {
    let Some(current) = *app.drag.read() else {
        return;
    };
    let point = event.data().client_coordinates();
    let scale = STAGE_W / STAGE_CSS_W;
    let x = current.origin.0 + (point.x - current.start.0) * scale;
    let y = current.origin.1 + (point.y - current.start.1) * scale;
    let module = current.module;
    let mut draft = app.draft;
    draft.with_mut(|s: &mut Settings| {
        block_mut(&mut s.subtitle_styles.blocks, module).position = Some(hearclear::HudPosition {
            x: (x / STAGE_W).clamp(0.0, 1.0),
            y: (y / STAGE_H).clamp(0.0, 1.0),
        });
    });
}

#[component]
fn LayoutPage() -> Element {
    let app = use_context::<App>();
    let settings = app.snapshot();
    let drag = *app.drag.read();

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
        .map(|(index, area)| Pick {
            index,
            name: area.name,
            sample: area.sample,
            rect: rect_of(index),
            active: drag.map(|d| d.module) == Some(index),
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
                    for pick in picks.iter().copied() {
                        div {
                            key: "{pick.index}",
                            class: if pick.active { "hud pick is-active" } else { "hud pick" },
                            style: pick_style(pick.rect),
                            onpointerdown: move |event: PointerEvent| drag_from(app, pick.index, pick.rect, event),
                            div { class: "hud-name", "{pick.name}" }
                            div { class: "hud-sample", "{pick.sample}" }
                            span { class: "grip" }
                        }
                    }
                }
            }
            div { class: "card-note",
                "拖动即生效，松手就写进 hearclear.json。位置存的是画面比例（0–1），换分辨率也不会跑位。"
            }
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
#[derive(Clone, Copy)]
struct Pick {
    index: usize,
    name: &'static str,
    sample: &'static str,
    rect: [f64; 4],
    active: bool,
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
                    div { class: "th", "前缀／分组标题" }
                    div { class: "th", "正文" }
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
                        rsx! {
                            div { key: "{index}", class: "tr cols-colors",
                                div { class: "area-name", "{name}" }
                                div { class: "inline",
                                    input {
                                        class: "input-num mono",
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
                                    value: "{secondary}",
                                    onchange: move |event: FormEvent| set(&|s: &mut Settings| {
                                        let text = event.value().trim().to_string();
                                        block_mut(&mut s.subtitle_styles.blocks, index).secondary_text_size =
                                            if text.is_empty() { None } else { text.parse().ok().filter(|v: &i32| (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(v)) };
                                    }),
                                }
                                input {
                                    class: "input-num mono",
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
                    label: "放不下时自动缩字",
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
    let root = settings.resource_dir.clone();
    let libraries = installed(&root);

    rsx! {
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "资源安装目录" }
                span { class: "spacer" }
                button {
                    class: "btn btn-sm",
                    onclick: move |_| {
                        let path = root.clone();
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
                div { class: "mono path-line", "{settings.resource_dir.display()}" }
            }
            div { class: "card-note", "字幕库装在这里的 .hearclear-libraries 下，每个版本一个目录。" }
        }
        div { class: "card",
            div { class: "card-head",
                span { class: "card-title", "已安装的字幕库" }
                span { class: "spacer" }
                span { class: "badge", "{libraries.len()}" }
            }
            div { class: "card-body",
                if libraries.is_empty() {
                    div { class: "empty", "这里还没装字幕库。安装器会把它放到上面的目录里。" }
                } else {
                    for (name, version) in libraries.iter() {
                        div { key: "{name}-{version}", class: "tr cols-libs",
                            div { class: "area-name", "{name}" }
                            div { class: "mono", "{version}" }
                            div { class: "badge ok", "已安装" }
                        }
                    }
                }
            }
            div { class: "card-note",
                "下载与安装仍在 hearclear-setup 里做：那里要解 zip、校验 SHA-256、重建索引，不适合放进设置窗口。"
            }
        }
    }
}

// ─────────────────────────── 关于 ───────────────────────────

#[component]
fn AboutPage() -> Element {
    let mut status = use_signal(|| None::<(bool, String)>);
    let mut checking = use_signal(|| false);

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
                            status.set(Some((true, "正在连接更新源…".into())));
                            spawn(async move {
                                let outcome = check_update();
                                checking.set(false);
                                status.set(Some(match outcome {
                                    Ok(Some(version)) => (true, format!("有新版本 v{version}，到发布页下载。")),
                                    Ok(None) => (true, "已经是最新版本。".into()),
                                    Err(error) => (false, error),
                                }));
                            });
                        },
                        if checking() { "检查中…" } else { "检查新版本" }
                    }
                    if let Some((ok, text)) = status.read().clone() {
                        span { class: if ok { "status ok" } else { "status bad" }, "{text}" }
                    }
                }
            }
            div { class: "card-note",
                "更新源 https://raw.githubusercontent.com/mpegavi/hearclear-updates/main/version.json。"
            }
        }
    }
}

fn check_update() -> Result<Option<String>, String> {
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
    onchange: EventHandler<String>,
) -> Element {
    rsx! {
        label { class: "field",
            span { class: "label", "{label}" }
            input {
                class: "input",
                value: "{value}",
                onchange: move |event: FormEvent| onchange.call(event.value()),
            }
            span { class: "unit", "{hint}" }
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
