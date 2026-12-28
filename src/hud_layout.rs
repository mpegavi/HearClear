//! The JSON layout exported by Veyra-LocalizationPlus's offline HUD editor.

use crate::{
    BlockPaint, LyricsMode, LyricsPosition, PoliceFeedMode, Result, Settings, SubtitlePosition,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const DESIGN_WIDTH: f64 = 1920.0;
const DESIGN_HEIGHT: f64 = 1080.0;
const MAX_FILE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Module {
    Dialogue,
    Npc,
    Lyrics,
    PoliceStatus,
    PoliceRadio,
}

impl Module {
    pub const ALL: [Self; 5] = [
        Self::Dialogue,
        Self::Lyrics,
        Self::Npc,
        Self::PoliceRadio,
        Self::PoliceStatus,
    ];

    /// Default HUD colors in the renderer's BGR order, [prefix, body].
    pub const fn default_inks(self) -> [[u8; 3]; 2] {
        let prefix = match self {
            Self::Dialogue => [189, 141, 243],
            Self::Lyrics => [217, 247, 236],
            Self::Npc => [165, 230, 247],
            Self::PoliceRadio | Self::PoliceStatus => [123, 214, 245],
        };
        let body = match self {
            Self::Lyrics => [217, 247, 236],
            _ => [251, 251, 251],
        };
        [prefix, body]
    }

    /// 默认色随「警情与警频外观」区分：上游 Veyra 外观下保持上游的语义色
    /// （警频角色标签默认近似警官蓝，正文近白；状态卡分组标题为灰白、正文白），
    /// 不再套用原版的蓝前缀。设置页的色块、灰字提示和渲染端使用同一份默认。
    pub const fn default_inks_for(self, upstream: bool) -> [[u8; 3]; 2] {
        if upstream {
            match self {
                Self::PoliceRadio => [[145, 182, 223], [250, 250, 250]],
                Self::PoliceStatus => [[196, 196, 196], [255, 255, 255]],
                _ => self.default_inks(),
            }
        } else {
            self.default_inks()
        }
    }
}

/// 面板里**与位置无关**的内容：字号、行距、留白、颜色等。
///
/// 位置（`bounds` 的 x/y）只决定「画到画布的哪里」，不影响「画什么」。
/// 位置预览的缓存键必须只看这个：把位置算进键里，每拖动一下都会重排一次
/// 文字（DirectWrite 排版 + 重新建位图都很贵），拖动直接卡成幻灯片。
///
/// 字幕带高（`bounds[3]`）算内容：它决定这块框能放下几行字。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PanelContent {
    /// 字幕带高度（游戏内的视口像素）。
    pub band_height: i32,
    pub font_size: i32,
    pub prefix_size: i32,
    pub secondary_size: i32,
    pub heading_size: i32,
    pub letter_spacing: i32,
    /// 放不下时是否缩字。
    pub fit_text: bool,
    /// 歌词两侧的音符字符。
    pub music_note: char,
    /// 颜色与不透明度。
    pub paint: BlockPaint,
    /// 顶部留白。
    pub top_inset: Option<i32>,
    /// 位置预览的等比缩放千分比（游戏内恒为 1000）。
    pub preview_scale_permille: i32,
    /// 缩放前的游戏内字号。
    pub design_font_size: i32,
    /// 缩放前的游戏内字幕带高度。
    pub design_band_height: i32,
    /// 字幕前缀标签使用的语言（跟随字幕数据库语言）。
    pub label_locale: crate::caption_layout::LabelLocale,
    /// 静态警频的说话人标签是否按角色着色。
    pub police_role_colors: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HudPanel {
    pub bounds: [i32; 4],
    pub font_size: i32,
    pub prefix_size: i32,
    pub secondary_size: i32,
    /// 警情卡标题的字号；其他区域与正文字号相同。
    pub heading_size: i32,
    pub letter_spacing: i32,
    /// 放不下时是否缩字；关掉时字号就是设定的值。
    pub fit_text: bool,
    /// 音乐歌词两侧的音符字符（默认 ♪）。
    pub music_note: char,
    pub paint: BlockPaint,
    pub top_inset: Option<i32>,
    /// 位置预览的等比缩放千分比（游戏内恒为 1000）。预览把面板缩进缩略图时，
    /// 排版里的绝对下限/阈值按这个比例换算，缩略图和游戏同一框高才会得出同样的行数。
    pub preview_scale_permille: i32,
    /// 缩放前的游戏内字号与字幕带高度（游戏内与当前值相同），供 `caption_layout`
    /// 的绝对阈值判定使用。
    pub design_font_size: i32,
    pub design_band_height: i32,
    /// 字幕前缀标签使用的语言（跟随字幕数据库语言）。
    pub label_locale: crate::caption_layout::LabelLocale,
    /// 静态警频的说话人标签是否按角色着色。
    pub police_role_colors: bool,
    /// 位置预览的画布尺寸、画布缩放比例（f32 bits）与歌词呈现模式；游戏内为 None。
    preview_box_size: [i32; 2],
    preview_scale_bits: u32,
    preview_lyrics_mode: Option<LyricsMode>,
    max_height: i32,
}

impl HudPanel {
    #[cfg(any(windows, test))]
    pub(crate) fn avoid_vertical(
        mut self,
        viewport: [i32; 4],
        obstacles: &[[i32; 4]],
    ) -> Option<Self> {
        let [x, old_y, width, height] = self.bounds;
        let [_, top, _, viewport_height] = viewport;
        let bottom = top + viewport_height;
        let gap = (viewport_height / 100).max(4);
        let blockers: Vec<_> = obstacles
            .iter()
            .filter(|&&[left, _, span, _]| x < left + span && left < x + width)
            .map(|&[_, y, _, h]| (y - gap, y + h + gap))
            .collect();
        let candidates =
            std::iter::once(old_y).chain(blockers.iter().flat_map(|&(a, b)| [a - height, b]));
        let y = candidates
            .filter(|&y| {
                y >= top
                    && y + height <= bottom
                    && blockers.iter().all(|&(a, b)| y >= b || y + height <= a)
            })
            .min_by_key(|&y| (y.abs_diff(old_y), y))?;
        self.bounds[1] = y;
        let available = if self.top_inset.is_some() {
            blockers
                .iter()
                .filter_map(|&(a, _)| (a >= y + height).then_some(a))
                .min()
                .unwrap_or(bottom)
                - y
        } else {
            y + height
                - blockers
                    .iter()
                    .filter_map(|&(_, b)| (b <= y).then_some(b))
                    .max()
                    .unwrap_or(top)
        };
        self.max_height = self.max_height.min(available).max(height);
        Some(self)
    }

    pub fn place(
        module: Module,
        [width, height]: [i32; 2],
        settings: &Settings,
        layout: Option<&HudLayout>,
    ) -> Self {
        let styles = &settings.subtitle_styles;
        let block = styles.blocks.get(module);
        let is_lyrics = module == Module::Lyrics;
        let recent_police = styles.police_feed == PoliceFeedMode::Recent;
        let upstream_police =
            styles.police_card_style == crate::settings::PoliceCardStyle::Upstream;
        let height_scale = f64::from(height) / DESIGN_HEIGHT;
        let viewport_scale = height_scale.min(f64::from(width) / DESIGN_WIDTH);
        // 上游 2.2.5.9 画布按 1920x1080 设计像素缩放：警情卡贴在左上角
        // (32,140)，名义尺寸 300x568；警频字幕默认同样从 (32,140) 起，拖放
        // 占用范围 620x324，实际窗宽高由字幕栈内容动态量体。
        let margin_x = (32.0 * viewport_scale).round() as i32;
        let margin_y = (140.0 * viewport_scale).round() as i32;
        let upstream_status_w = (300.0 * viewport_scale).round() as i32;
        let upstream_status_h = (568.0 * viewport_scale).round() as i32;
        let upstream_radio_w = (620.0 * viewport_scale).round() as i32;
        let upstream_radio_h = (324.0 * viewport_scale).round() as i32;
        let lyrics_mode = styles.lyrics_mode(layout);
        let imported = layout
            .filter(|_| !is_lyrics || styles.lyrics_position == LyricsPosition::FollowLayout)
            .map(|layout| layout.place_adjusted(module, width as u32, height as u32, block));

        let font_size = match (block.text_size, imported) {
            (Some(size), _) => f64::from(size) * viewport_scale,
            (None, Some(target)) => {
                let size = match module {
                    Module::PoliceStatus if upstream_police => 18,
                    Module::PoliceRadio if upstream_police => 24,
                    Module::PoliceStatus => 22,
                    Module::Lyrics => styles.lyrics_size.unwrap_or(27),
                    _ => 27,
                };
                f64::from(size) * target.scale * viewport_scale
            }
            (None, None) => {
                let size = match module {
                    Module::PoliceStatus if upstream_police => 18,
                    Module::PoliceRadio if upstream_police => 24,
                    Module::Lyrics => styles.lyrics_size.unwrap_or(settings.text_size),
                    Module::PoliceStatus => settings.text_size * 4 / 5,
                    _ => settings.text_size,
                };
                f64::from(size) * viewport_scale
            }
        };
        // 下限统一：同一个字号在哪个区域都是同一个字。设置界面用同一个常量
        // 校验，存进来的值就是画出来的值。
        let min_font = crate::settings::MIN_RENDERED_FONT_SIZE;
        let font_size = (font_size.round() as i32).clamp(min_font, crate::settings::MAX_FONT_SIZE);
        // 警情卡整张卡片的尺寸都从 `font_size` 派生（标题、标签、行距、内边距、
        // 边框），所以「正文字号」只需要在这里乘一个比例，其余会一起跟着变。
        //
        // 字号只有一个入口：外观页里给警情卡填的正文字号。`police_card_scale`
        // 只是旧配置的兼容手段——卡片没单独设过字号时，才用它缩放继承来的
        // 字号；一旦设过绝对字号，百分比就不再叠加，免得两处互相打架。
        let font_size =
            if module == Module::PoliceStatus && block.text_size.is_none() && !upstream_police {
                (font_size * i32::from(styles.police_card_scale()) / 100)
                    .clamp(min_font, crate::settings::MAX_FONT_SIZE)
            } else {
                font_size
            };
        let prefix_size = block
            .paint
            .prefix_size
            .map_or_else(
                || match module {
                    Module::Lyrics => font_size * 5 / 3,
                    Module::PoliceStatus if upstream_police => {
                        (f64::from(font_size) * 17.0 / 18.0).round() as i32
                    }
                    Module::PoliceRadio if upstream_police => font_size,
                    Module::PoliceStatus => font_size * 3 / 4,
                    // 上游 GameSubCaption：前缀与正文同字号同字重，只有颜色不同。
                    Module::Dialogue | Module::Npc => font_size,
                    _ => font_size * 4 / 5,
                },
                |size| (f64::from(size) * viewport_scale).round() as i32,
            )
            .clamp(
                crate::settings::MIN_FONT_SIZE,
                crate::settings::MAX_FONT_SIZE,
            );
        let secondary_size = block
            .secondary_text_size
            .map(|size| (f64::from(size) * viewport_scale).round() as i32)
            .unwrap_or_else(|| match module {
                Module::PoliceStatus if upstream_police => {
                    (f64::from(font_size) * 15.0 / 18.0).round() as i32
                }
                Module::PoliceRadio if upstream_police => {
                    (f64::from(font_size) * 19.0 / 24.0).round() as i32
                }
                Module::PoliceStatus => font_size * 2 / 3,
                Module::PoliceRadio => font_size * 3 / 4,
                _ => font_size * 4 / 5,
            })
            .clamp(
                crate::settings::MIN_FONT_SIZE,
                crate::settings::MAX_FONT_SIZE,
            );
        let heading_size = if module == Module::PoliceStatus {
            block
                .heading_text_size
                .map(|size| (f64::from(size) * viewport_scale).round() as i32)
                .unwrap_or_else(|| {
                    if upstream_police {
                        (f64::from(font_size) * 20.0 / 18.0).round() as i32
                    } else {
                        font_size + font_size / 7
                    }
                })
        } else {
            font_size
        }
        .clamp(
            crate::settings::MIN_FONT_SIZE,
            crate::settings::MAX_FONT_SIZE,
        );
        let [mut x, mut y, mut panel_width, mut panel_height] = if let Some(target) = imported {
            [target.x, target.y, target.width, target.height].map(|value| value.round() as i32)
        } else {
            let base_font = (f64::from(settings.text_size) * viewport_scale).round() as i32;
            let caption_height = (font_size * 5).min(height / 2);
            let base_height = (base_font.clamp(16, 96) * 5).min(height / 2);
            let margin = (f64::from(height) * settings.bottom_margin).round() as i32;
            let dialogue_top = height - margin - caption_height;
            let caption_width = width * 84 / 100;
            let center = (width - caption_width) / 2;
            match module {
                Module::Dialogue => [center, dialogue_top, caption_width, caption_height],
                Module::Npc => [
                    center,
                    dialogue_top - base_height,
                    caption_width,
                    caption_height,
                ],
                Module::PoliceRadio => {
                    if upstream_police {
                        // 上游警频字幕条默认在左上角 policeStack 内，位于警情卡
                        // 下方；名义拖放范围 620x324。
                        [
                            margin_x,
                            margin_y,
                            upstream_radio_w.max(1),
                            upstream_radio_h.max(1),
                        ]
                    } else {
                        [width * 3 / 100, height / 8, width / 3, caption_height]
                    }
                }
                Module::PoliceStatus if upstream_police => [
                    margin_x,
                    margin_y,
                    upstream_status_w.max(1),
                    upstream_status_h.max(1),
                ],
                Module::PoliceStatus => {
                    let [radio_x, radio_y, radio_width, radio_rows] =
                        Self::place(Module::PoliceRadio, [width, height], settings, layout).bounds;
                    let gap = (width * 2 / 100).max(8);
                    let room = width - (radio_x + radio_width + gap);
                    let stacked = recent_police && styles.blocks.police_radio.position.is_none();
                    // 默认卡宽 360（1080p 基准），按窗口高度等比缩放；
                    // 卡片高度内容自适应，但最高 420（同样按基准换算）。
                    let card_width = (f64::from(styles.police_card_width()) * f64::from(height)
                        / DESIGN_HEIGHT)
                        .round() as i32;
                    let card_height = f64::from(height) * 420.0 / DESIGN_HEIGHT;
                    // 列表的高度按文字行数量体，静态布局算不出它的真实高度：
                    // 卡片压在列表下面时，列表长到 6 条就会被盖住两行（现场表现
                    // 就是「设置 6 条只看到 4 条」）。所以列表与卡片改成并排：
                    // 列表在左、卡片在右，两者各自吃满整列高度，互不遮挡。
                    if stacked && !upstream_police && room >= font_size * 8 {
                        [
                            radio_x + radio_width + gap,
                            radio_y,
                            card_width.max(font_size * 4).min(room),
                            ((height - radio_y) as f64).min(card_height) as i32,
                        ]
                    } else {
                        let top = if stacked {
                            radio_y + radio_rows + 8
                        } else {
                            height / 8 + base_height + 8
                        };
                        [
                            width * 3 / 100,
                            top,
                            card_width,
                            ((height - top) as f64).min(card_height) as i32,
                        ]
                    }
                }
                Module::Lyrics if styles.lyrics_position.compact() => {
                    let edge = height / 20;
                    let rows = font_size * 3;
                    let top = if styles.lyrics_position == LyricsPosition::Top {
                        edge
                    } else {
                        height - edge - rows
                    };
                    [width / 8, top, width * 3 / 4, rows]
                }
                Module::Lyrics => {
                    let left = if styles.lyrics_position == LyricsPosition::Left {
                        width * 3 / 100
                    } else {
                        width * 72 / 100
                    };
                    [left, height / 5, width / 4, height * 39 / 100]
                }
            }
        };
        // 对白字幕的三档锚点：Top 贴顶、AboveOfficial 顶到官方字幕带上方、
        // Below 维持原来的固定槽位（默认，行为不变）。
        if imported.is_none() && module == Module::Dialogue {
            let margin = (f64::from(height) * settings.bottom_margin).round() as i32;
            let top_limit = height / 12;
            let bottom_limit = height - margin - panel_height;
            match styles.subtitle_position {
                SubtitlePosition::Below => {}
                SubtitlePosition::Top => y = top_limit,
                SubtitlePosition::AboveOfficial => {
                    // 官方字幕带在 76% 处；再留 2% 高度做呼吸间距。
                    let band_top = height * 76 / 100;
                    let gap = (height / 50).max(4);
                    y = band_top - gap - panel_height;
                }
            }
            y = y.clamp(top_limit, bottom_limit.max(top_limit));
        }
        if is_lyrics {
            match lyrics_mode {
                LyricsMode::Scroll => {
                    panel_width = panel_width.max(font_size * 11);
                    panel_height = panel_height.max(font_size * 8);
                }
                LyricsMode::SingleLine => {
                    panel_width = panel_width.max(width / 2);
                    panel_height = (font_size * 2).max(prefix_size * 6 / 5);
                }
            }
        } else if module == Module::PoliceRadio && recent_police && !upstream_police {
            panel_width = panel_width.max(font_size * 12);
            let rows = i32::from(styles.recent_police_lines()).max(1);
            // 每行实际占 `4/3 font_size`，再加上下留白；上限给到 52% 屏幕，
            // 否则「设置 6 条」会被屏幕高度提前截断（窗口自己也会按内容量体）。
            panel_height =
                panel_height.max((font_size * (3 * rows / 2 + 2)).min(height * 52 / 100));
        } else if module == Module::PoliceRadio && upstream_police {
            // 上游外观的窗宽高由字幕栈按内容量体；布局框只保留拖放范围。
            panel_width = panel_width.max(upstream_radio_w);
            panel_height = panel_height.max(upstream_radio_h);
        } else if module == Module::PoliceStatus && upstream_police {
            // 上游警情卡名义范围固定 300x568（1080p 基准）；实际卡宽高由
            // 动态状态卡按内容在 260..300 / 上限 520 内量体。
            panel_width = panel_width.max(upstream_status_w);
            panel_height = panel_height.max(upstream_status_h);
        } else if module == Module::PoliceStatus {
            // 卡宽默认 360（1080p 基准），可配 260–420，按当前窗口高度
            // 等比缩放；用户在布局里固定过模块尺寸时（下面的 `block.size`）仍以用户为准。
            let card_width = (f64::from(styles.police_card_width()) * f64::from(height)
                / DESIGN_HEIGHT)
                .round() as i32;
            // 卡宽由设置决定（不随字号膨胀），字大了就多折几行、卡片变高。
            panel_width = panel_width.max(card_width);
        } else if block.text_size.is_some() {
            panel_height = panel_height.max(font_size * 5);
        }
        if let Some(size) = block.size {
            panel_width = (size.width * f64::from(width)).round() as i32;
            panel_height = (size.height * f64::from(height)).round() as i32;
        }
        panel_width = panel_width.clamp(1, width.max(1));
        panel_height = panel_height.clamp(1, height.max(1));
        if let Some(position) = block.position {
            let (min_width, min_height) = if block.size.is_some() {
                (panel_width, panel_height)
            } else {
                (
                    panel_width.min(font_size * 9),
                    panel_height.min(font_size * 3),
                )
            };
            x = ((position.x * f64::from(width)).round() as i32)
                .clamp(0, (width - min_width).max(0));
            y = ((position.y * f64::from(height)).round() as i32)
                .clamp(0, (height - min_height).max(0));
            panel_width = panel_width.min((width - x).max(1));
            panel_height = panel_height.min((height - y).max(1));
        } else {
            x = x.clamp(0, (width - panel_width).max(0));
            y = y.clamp(0, (height - panel_height).max(0));
        }
        let top_inset = imported
            .map(|target| (4.0 * target.scale).round() as i32)
            .or_else(|| {
                (is_lyrics
                    || module == Module::PoliceStatus
                    || module == Module::PoliceRadio && recent_police)
                    .then_some((4.0 * viewport_scale).round() as i32)
            });
        let max_height = if module == Module::PoliceStatus || block.size.is_some() {
            // 方案 §06.2 / T25：警情卡动态高度最高 420（1080p 基准，按窗口高度
            // 缩放），超过时折叠成「还有 N 条」，不能被 top_inset 放宽到整屏。
            // 用户固定尺寸/导入布局同理，不超出面板自身高度。
            panel_height
        } else if top_inset.is_some() {
            height - y
        } else {
            y + panel_height
        };
        Self {
            bounds: [x, y, panel_width, panel_height],
            font_size,
            prefix_size,
            secondary_size,
            heading_size,
            letter_spacing: (f64::from(block.letter_spacing) * height_scale).round() as i32,
            fit_text: block.fit_text(),
            music_note: block.music_note(),
            paint: block.paint,
            top_inset,
            preview_scale_permille: 1000,
            design_font_size: font_size,
            design_band_height: panel_height,
            label_locale: crate::caption_layout::LabelLocale::from_language(&settings.language),
            police_role_colors: styles.police_role_colors(),
            preview_box_size: [0, 0],
            preview_scale_bits: 0,
            preview_lyrics_mode: None,
            max_height: max_height.max(panel_height),
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn fit_content(&mut self, required_height: i32) {
        let previous = self.bounds[3];
        // max_height 是「可用空间」的上限，可能比当前面板还矮——例如快捷键
        // 提示条用 [width, 48] 建面板后把高度改成 48，而 place() 算出的可用
        // 高度只有 41。下限不能高于上限，否则 i32::clamp 会 panic，一次 panic
        // 就会把整个覆盖层线程打死（字幕全没、快捷键也失效）。
        let ceiling = self.max_height.max(previous);
        let height = required_height.clamp(previous, ceiling);
        if self.top_inset.is_none() {
            self.bounds[1] -= height - previous;
        }
        self.bounds[3] = height;
    }

    #[cfg(windows)]
    pub(crate) fn set_preview_height(&mut self, height: i32) {
        self.bounds[3] = height;
        self.max_height = height;
    }

    /// 这块面板里**与位置无关**的内容（字号、行距、留白、颜色……）。
    ///
    /// 位置预览的缓存键用它：位置只决定画到画布的哪里，不影响画什么。
    pub fn content(&self) -> PanelContent {
        PanelContent {
            band_height: self.bounds[3],
            font_size: self.font_size,
            prefix_size: self.prefix_size,
            secondary_size: self.secondary_size,
            heading_size: self.heading_size,
            letter_spacing: self.letter_spacing,
            fit_text: self.fit_text,
            music_note: self.music_note,
            paint: self.paint,
            top_inset: self.top_inset,
            preview_scale_permille: self.preview_scale_permille,
            design_font_size: self.design_font_size,
            design_band_height: self.design_band_height,
            label_locale: self.label_locale,
            police_role_colors: self.police_role_colors,
        }
    }

    /// 位置预览调用：记下这块框在画布上的尺寸、画布缩放比例与歌词模式，
    /// 供「可显示 N 行」读数按与绘制完全相同的画面帧计算行数。
    pub fn set_preview_geometry(
        &mut self,
        box_size: [i32; 2],
        preview_scale: f32,
        lyrics_mode: LyricsMode,
    ) {
        self.preview_box_size = [box_size[0].max(1), box_size[1].max(1)];
        self.preview_scale_bits = preview_scale.max(0.0).to_bits();
        self.preview_lyrics_mode = Some(lyrics_mode);
    }

    #[cfg(any(windows, test))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn preview_geometry(&self) -> Option<([i32; 2], f32, LyricsMode)> {
        let lyrics_mode = self.preview_lyrics_mode?;
        Some((
            self.preview_box_size,
            f32::from_bits(self.preview_scale_bits),
            lyrics_mode,
        ))
    }
}

/// 预览框的画布像素宽换算回 1920×1080 设计稿宽度，供上游引擎按框宽重排。
///
/// 预览画布是整个视口的缩略图，所以「画布像素 → 设计稿像素」的比例就是视口
/// 比例；这里把它换算回来，上游引擎就按这块框自己的设计宽度排版（折行、
/// 警情卡的宽度上限都跟着框走）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn preview_design_width(width: i32, preview_scale: f32) -> f32 {
    (width as f32 / preview_scale.max(1e-3)).max(1.0)
}

/// 上游预览的缩放系数：先按视口比例直出，再按内容包围盒 fit 一次。
///
/// `preview_scale` 是「设计像素 → 预览画布像素」的比例（和真实 HUD 同一口径）；
/// `box_size` 是预览框的画布像素，`content_size` 是上游内容的设计像素包围盒。
/// 两者相除就是「把整块内容塞进框里」需要的比例，取与视口比例的较小者：
///
/// * 框够大时比例就是视口比例，上游内容与真实 HUD 逐像素一致，字相对框一样大；
/// * 框不够大时整块等比缩小，内容完整可见，不会被裁掉一半。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn upstream_preview_scale(
    preview_scale: f32,
    box_size: [i32; 2],
    content_size: [f32; 2],
) -> f32 {
    let mut scale = preview_scale.max(0.05);
    let [box_width, box_height] = box_size;
    let [content_width, content_height] = content_size;
    if content_width > 0.0 && box_width > 0 {
        scale = scale.min(box_width as f32 / content_width);
    }
    if content_height > 0.0 && box_height > 0 {
        scale = scale.min(box_height as f32 / content_height);
    }
    scale.max(0.05)
}

/// 把模块面板放到视口里的最终位置（视口原点 + 设计坐标）。
#[cfg(any(windows, test))]
pub(crate) fn place(
    module: Module,
    [x, y, width, height]: [i32; 4],
    settings: &Settings,
    layout: Option<&HudLayout>,
) -> HudPanel {
    let mut panel = HudPanel::place(module, [width, height], settings, layout);
    panel.bounds[0] += x;
    panel.bounds[1] += y;
    panel
}

/// 上游 2.2.5.9：警情卡与警频字幕条默认共享左上角 policeStack 锚点。
/// 两者名义框重叠是设计，不是碰撞，不能被通用避让规则推走。
#[cfg(any(windows, test))]
pub(crate) fn upstream_police_shares_anchor(
    module: Module,
    style: crate::settings::PoliceCardStyle,
) -> bool {
    style == crate::settings::PoliceCardStyle::Upstream
        && matches!(module, Module::PoliceRadio | Module::PoliceStatus)
}

/// 按视口与可见模块算出一组面板位置。
#[cfg(any(windows, test))]
#[allow(dead_code)]
pub(crate) fn compose_panels(
    bounds: [i32; 4],
    settings: &Settings,
    layout: Option<&HudLayout>,
    active: [bool; Module::ALL.len()],
) -> [Option<HudPanel>; Module::ALL.len()] {
    compose_panels_with_subtitles(bounds, settings, layout, active, 0)
}

/// 同 `compose_panels`，但按游戏原生剧情字幕当前在屏行数 `native_subtitles`
/// 动态扩大下方保留的字幕带：没有 / 单行保持原位（76%–86%），多出一行往上多
/// 占 4% 屏高（最多 3 行，64%–86%），自动摆放的面板会跟着上抬（像上游 v1.2.0
/// 的原生对白避让）。
#[cfg(any(windows, test))]
pub(crate) fn compose_panels_with_subtitles(
    bounds: [i32; 4],
    settings: &Settings,
    layout: Option<&HudLayout>,
    active: [bool; Module::ALL.len()],
    native_subtitles: u8,
) -> [Option<HudPanel>; Module::ALL.len()] {
    let [x, y, width, height] = bounds;
    let mut obstacles = Vec::with_capacity(7);
    let extra_rows = i32::from(native_subtitles.saturating_sub(1)).min(3);
    let band_top = height * (76 - 4 * extra_rows) / 100;
    let band_bottom = height * 86 / 100;
    obstacles.push([
        x + width / 10,
        y + band_top,
        width * 8 / 10,
        (band_bottom - band_top).max(height / 10),
    ]);
    let mut result = Module::ALL.map(|module| {
        let block = settings.subtitle_styles.blocks.get(module);
        let imported = layout.is_some()
            && (module != Module::Lyrics
                || settings.subtitle_styles.lyrics_position == crate::LyricsPosition::FollowLayout);
        (imported || block.position.is_some()).then(|| place(module, bounds, settings, layout))
    });
    let mut pinned = [false; Module::ALL.len()];
    for (i, panel) in result.iter_mut().enumerate() {
        if active[i] {
            if let Some(panel) = panel {
                pinned[i] = true;
                obstacles.push(panel.bounds);
            }
        } else {
            *panel = None;
        }
    }
    // Preserve the broadcast anchor, then place the detail card and dialogue.
    // Lyrics yield to readable speech if the same portion of the screen is needed.
    let card_style = settings.subtitle_styles.police_card_style;
    for index in [3, 4, 0, 2, 1] {
        if !active[index] || pinned[index] {
            continue;
        }
        let module = Module::ALL[index];
        let base = place(module, bounds, settings, layout);
        // 上游 2.2.5.9 的警情卡与警频默认共享左上角 policeStack 锚点：
        // 警情卡与警频名义框重叠是设计，不是碰撞，不能被通用避让推走。
        let available = if upstream_police_shares_anchor(module, card_style) {
            Some(base)
        } else {
            base.avoid_vertical(bounds, &obstacles).or_else(|| {
                let minimum = if module == Module::PoliceStatus { 6 } else { 3 };
                let [_, _, _, height] = base.bounds;
                let mut compact = base;
                compact.bounds[3] = (base.font_size * minimum).min(height);
                if base.top_inset.is_none() {
                    compact.bounds[1] += height - compact.bounds[3];
                }
                compact.avoid_vertical(bounds, &obstacles)
            })
        };
        result[index] = available.or_else(|| (module != Module::Lyrics).then_some(base));
        if let Some(panel) = result[index] {
            obstacles.push(panel.bounds);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 位置预览的缓存键不能带位置：只挪位置不该让预览重排一遍文字。
    #[test]
    fn 位置变了不影响面板内容() {
        let settings = Settings::default();
        let panel = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        let mut moved = panel;
        moved.bounds[0] += 200;
        moved.bounds[1] += 100;
        assert_eq!(panel.content(), moved.content());
        // 字幕带高变了就是内容变了（这块框能放下几行字变了）。
        let mut taller = panel;
        taller.bounds[3] += 40;
        assert_ne!(panel.content(), taller.content());
        // 字号、行距、留白变了也都是内容变了。
        let mut bigger = panel;
        bigger.font_size += 2;
        assert_ne!(panel.content(), bigger.content());
    }

    #[test]
    fn subtitle_band_avoidance_preserves_the_viewport_origin() {
        let settings = Settings::default();
        let mut panel = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        panel.bounds[0] += 200;
        panel.bounds[1] += 100;
        let [x, _, width, height] = panel.bounds;
        let native_top = 100 + 1080 * 76 / 100;
        let repositioned = panel
            .avoid_vertical([200, 100, 1920, 1080], &[[392, native_top, 1536, 108]])
            .unwrap();
        assert_eq!(
            repositioned.bounds,
            [x, native_top - 10 - height, width, height]
        );
    }

    /// 快捷键提示条（toast）用 [width, 48] 建面板后把高度改成 48；量体时
    /// 不能因为 max_height 比 48 小而 panic——一次 panic 会把整个覆盖层线程打死。
    #[test]
    fn fitting_a_short_panel_never_panics() {
        let settings = Settings::default();
        let mut panel = HudPanel::place(Module::Dialogue, [400, 48], &settings, None);
        panel.bounds = [20, 20, 400, 48];
        panel.fit_content(panel.bounds[3]);
        assert_eq!(panel.bounds[3], 48);
    }

    #[test]
    fn subtitle_position_anchors_above_or_below_the_official_band() {
        let below = HudPanel::place(Module::Dialogue, [1920, 1080], &Settings::default(), None);

        let mut settings = Settings::default();
        settings.subtitle_styles.subtitle_position = SubtitlePosition::Top;
        let top = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        assert_eq!(top.bounds[1], 1080 / 12);
        assert_eq!(top.bounds[3], below.bounds[3]);

        settings.subtitle_styles.subtitle_position = SubtitlePosition::AboveOfficial;
        let above = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        let expected = 1080 * 76 / 100 - (1080 / 50).max(4) - above.bounds[3];
        assert_eq!(above.bounds[1], expected);
        assert!(above.bounds[1] + above.bounds[3] <= 1080);
        // Top and AboveOfficial both sit above the default below-the-band slot.
        assert!(top.bounds[1] < below.bounds[1] && above.bounds[1] < below.bounds[1]);
    }

    #[test]
    fn the_police_card_stands_beside_the_feed_so_every_configured_row_shows() {
        // 列表的高度由文字量体决定，静态布局算不出真实高度；卡片压在下面时
        // 6 条只能露出 4 条。并排以后列表右缘必须小于卡片左缘，两者互不遮挡。
        let settings = Settings::default();
        for [width, height] in [[1280, 720], [1920, 1080], [2560, 1440], [3440, 1440]] {
            let feed = HudPanel::place(Module::PoliceRadio, [width, height], &settings, None);
            let card = HudPanel::place(Module::PoliceStatus, [width, height], &settings, None);
            assert!(
                feed.bounds[0] + feed.bounds[2] <= card.bounds[0],
                "{width}x{height}: feed {} overlaps card {}",
                feed.bounds[0] + feed.bounds[2],
                card.bounds[0]
            );
            assert!(card.bounds[0] + card.bounds[2] <= width);
            assert!(card.bounds[1] + card.bounds[3] <= height);
        }
    }

    #[test]
    fn the_police_card_never_grows_past_420_at_1080p() {
        // 方案 §06.2：高度内容自适应，但 1080p 基准下最高 420；字号再大也只多折行。
        let mut settings = Settings::default();
        settings.subtitle_styles.blocks.police_status.text_size =
            Some(crate::settings::MAX_FONT_SIZE);
        let mut card = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert!(
            card.bounds[3] <= 420,
            "card height {} must stay within 420",
            card.bounds[3]
        );
        // 内容再多，窗口也只在 420 内长高；超出部分由卡片折叠成「还有 N 条」。
        card.fit_content(20_000);
        assert_eq!(card.bounds[3], 420);
    }

    #[test]
    fn the_police_card_height_cap_scales_with_the_viewport() {
        let settings = Settings::default();
        for ([width, height], cap) in [([1920, 1080], 420), ([2560, 1440], 560)] {
            let mut card = HudPanel::place(Module::PoliceStatus, [width, height], &settings, None);
            card.fit_content(20_000);
            assert_eq!(card.bounds[3], cap, "{width}x{height}");
        }
    }

    #[test]
    fn the_police_card_is_360_wide_at_1080p_and_follows_the_setting() {
        // 1080p 基准 360px，1440p 等比 480px；设置里填的数按高度缩放。
        let settings = Settings::default();
        let card = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert_eq!(card.bounds[2], 360);
        let card = HudPanel::place(Module::PoliceStatus, [2560, 1440], &settings, None);
        assert_eq!(card.bounds[2], 480);
        let mut narrow = Settings::default();
        narrow.subtitle_styles.police_card_width = Some(260);
        let card = HudPanel::place(Module::PoliceStatus, [1920, 1080], &narrow, None);
        assert_eq!(card.bounds[2], 260);
    }

    #[test]
    fn the_police_card_heading_has_its_own_size() {
        // 卡片上每一处字都有入口：标题不再只能跟着正文按 8/7 走。
        let mut settings = Settings::default();
        settings.subtitle_styles.blocks.police_status.text_size = Some(40);
        let panel = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert_eq!(panel.heading_size, 40 + 40 / 7);

        settings
            .subtitle_styles
            .blocks
            .police_status
            .heading_text_size = Some(72);
        let panel = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert_eq!(panel.heading_size, 72);

        // 其他区域没有卡片标题，填了也不生效。
        settings.subtitle_styles.blocks.dialogue.heading_text_size = Some(70);
        let dialogue = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        assert_eq!(dialogue.heading_size, dialogue.font_size);
    }

    #[test]
    fn a_hand_placed_feed_keeps_the_card_below_it() {
        // 玩家自己给列表定过位置时不再猜它的高度，卡片退回列表下方（旧行为）。
        let mut settings = Settings::default();
        settings.subtitle_styles.blocks.police_radio.position =
            Some(crate::settings::HudPosition { x: 0.03, y: 0.125 });
        let [width, height] = [1920, 1080];
        let feed = HudPanel::place(Module::PoliceRadio, [width, height], &settings, None);
        let card = HudPanel::place(Module::PoliceStatus, [width, height], &settings, None);
        assert!(card.bounds[1] > feed.bounds[1]);
    }

    #[test]
    fn upstream_police_panels_share_the_2259_top_left_anchor_and_footprints() {
        // 上游 2.2.5.9：警情卡与警频字幕条默认同属左上角 policeStack，
        // 边距 32,140；警情名义 300x568，警频拖放范围 620x324。字幕条实际
        // 位置由渲染端按卡片/通报高度动态叠在下方，不再靠静态布局留高度。
        let mut settings = Settings::default();
        settings.subtitle_styles.police_card_style = crate::settings::PoliceCardStyle::Upstream;
        let [width, height] = [1920, 1080];
        let radio = HudPanel::place(Module::PoliceRadio, [width, height], &settings, None);
        let card = HudPanel::place(Module::PoliceStatus, [width, height], &settings, None);
        assert_eq!(radio.bounds, [32, 140, 620, 324]);
        assert_eq!(card.bounds, [32, 140, 300, 568]);
        assert_eq!(footprint(Module::PoliceStatus, 0.02, 0.13), (300.0, 568.0));
        assert_eq!(footprint(Module::PoliceRadio, 0.02, 0.13), (620.0, 324.0));

        // 双语 Recent 多行只改变动态字幕窗的内容高度，名义拖放框不变。
        settings.subtitle_styles.police_feed = PoliceFeedMode::Recent;
        settings.subtitle_styles.police_recent_lines = Some(3);
        settings.display = crate::settings::Display::Bilingual;
        let bilingual = HudPanel::place(Module::PoliceRadio, [width, height], &settings, None);
        assert_eq!(bilingual.bounds, [32, 140, 620, 324]);

        // 2K 按 1920x1080 比例缩放同一锚点与尺寸。
        let radio = HudPanel::place(Module::PoliceRadio, [2560, 1440], &settings, None);
        let card = HudPanel::place(Module::PoliceStatus, [2560, 1440], &settings, None);
        assert_eq!(radio.bounds, [43, 187, 827, 432]);
        assert_eq!(card.bounds, [43, 187, 400, 757]);

        // 玩家单独拖过警频位置时保留该位置（此时不再与状态卡同锚点，
        // 字幕条按自己的位置显示，不做卡片下方偏移）。
        settings.subtitle_styles.blocks.police_radio.position =
            Some(crate::settings::HudPosition { x: 0.5, y: 0.5 });
        let moved = HudPanel::place(Module::PoliceRadio, [width, height], &settings, None);
        assert_eq!(moved.bounds[0], 960);
        assert_eq!(moved.bounds[1], 540);
    }

    #[test]
    fn composed_upstream_panels_keep_the_shared_police_anchor() {
        // 上游 2.2.5.9：警情卡与警频字幕条落在同一个左上角锚点，
        // 名义框重叠是设计，通用避让不能把它们推开（否则字幕会跳位置）。
        let mut settings = Settings::default();
        settings.subtitle_styles.police_card_style = crate::settings::PoliceCardStyle::Upstream;
        let active = [false, false, false, true, true];
        let panels = compose_panels([0, 0, 1920, 1080], &settings, None, active);
        let index_of = |module: Module| {
            Module::ALL
                .iter()
                .position(|candidate| *candidate == module)
                .expect("module slot")
        };
        let radio = panels[index_of(Module::PoliceRadio)].expect("radio panel");
        let card = panels[index_of(Module::PoliceStatus)].expect("status panel");
        assert_eq!(radio.bounds, [32, 140, 620, 324]);
        assert_eq!(card.bounds, [32, 140, 300, 568]);
        assert_eq!(radio.bounds[0], card.bounds[0]);
        assert_eq!(radio.bounds[1], card.bounds[1]);

        // 常驻卡仍然按通用避让排布，不会因为上游模式被固定住。
        settings.subtitle_styles.police_card_style = crate::settings::PoliceCardStyle::Persistent;
        assert!(!upstream_police_shares_anchor(
            Module::PoliceRadio,
            settings.subtitle_styles.police_card_style
        ));
        let panels = compose_panels([0, 0, 1920, 1080], &settings, None, active);
        let radio = panels[index_of(Module::PoliceRadio)].expect("radio panel");
        let card = panels[index_of(Module::PoliceStatus)].expect("status panel");
        assert_ne!(
            (radio.bounds[0], radio.bounds[1]),
            (card.bounds[0], card.bounds[1]),
            "persistent card keeps the regular collision avoidance"
        );
    }

    #[test]
    fn a_font_size_above_the_ceiling_is_clamped_to_the_ceiling() {
        // 上限 80：配置文件里被手改出来的 200 / 300 画到屏上就是 80。
        let mut settings = Settings::default();
        settings.text_size = 200;
        let dialogue = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        assert_eq!(dialogue.font_size, crate::settings::MAX_FONT_SIZE);

        settings.subtitle_styles.blocks.police_radio.text_size = Some(300);
        let police = HudPanel::place(Module::PoliceRadio, [1920, 1080], &settings, None);
        assert_eq!(police.font_size, crate::settings::MAX_FONT_SIZE);
    }

    /// 同一个字号，五个区域必须是同一个像素——「一样大小就是一样大小」。
    #[test]
    fn one_number_means_one_size_in_every_area() {
        let mut settings = Settings::default();
        settings.text_size = 40;
        for area in Module::ALL {
            settings.subtitle_styles.blocks.get_mut(area).text_size = Some(40);
        }
        let sizes: Vec<i32> = Module::ALL
            .iter()
            .map(|area| HudPanel::place(*area, [1920, 1080], &settings, None).font_size)
            .collect();
        assert!(
            sizes.iter().all(|size| *size == sizes[0]),
            "五个区域填 40 却得到不同字号：{sizes:?}"
        );
        assert!(sizes[0] > 0);
    }

    /// 小号不再按区域走两套下限（原来歌词/导入布局 10，其它 13）。
    #[test]
    fn a_tiny_font_is_clamped_the_same_way_everywhere() {
        let mut settings = Settings::default();
        for area in Module::ALL {
            settings.subtitle_styles.blocks.get_mut(area).text_size = Some(4);
        }
        let sizes: Vec<i32> = Module::ALL
            .iter()
            .map(|area| HudPanel::place(*area, [1920, 1080], &settings, None).font_size)
            .collect();
        assert!(
            sizes
                .iter()
                .all(|size| *size == crate::settings::MIN_RENDERED_FONT_SIZE),
            "下限应统一为 {}：{sizes:?}",
            crate::settings::MIN_RENDERED_FONT_SIZE
        );
    }

    #[test]
    fn font_size_follows_the_smaller_of_the_two_viewport_ratios() {
        // 16:9 stays exactly as before; a tall frame shrinks the type to the
        // width ratio instead of blowing it up with the height ratio.
        let wide = HudPanel::place(Module::Dialogue, [1920, 1080], &Settings::default(), None);
        let tall = HudPanel::place(Module::Dialogue, [1080, 1920], &Settings::default(), None);
        let text = Settings::default().text_size;
        let expected = ((f64::from(text) * (1080.0 / 1920.0)).round() as i32).clamp(
            crate::settings::MIN_RENDERED_FONT_SIZE,
            crate::settings::MAX_FONT_SIZE,
        );
        assert_eq!(tall.font_size, expected);
        assert!(
            tall.font_size < wide.font_size,
            "{} {}",
            tall.font_size,
            wide.font_size
        );
    }

    #[test]
    fn a_layout_round_trips_through_the_editor_json() {
        let original = layout();
        let (x, y, scale, width) = original.anchor(Module::Npc);
        let json = original.to_json().unwrap();
        let reparsed = HudLayout::parse(json.as_bytes()).unwrap();
        assert_eq!(reparsed.anchor(Module::Npc), (x, y, scale, width));
        assert!(json.contains("policeStatus") && json.contains("policeRadio"));
    }

    fn layout() -> HudLayout {
        HudLayout::parse(
            br#"{"version":1,"modules":{
                "dialogue":{"x":0,"y":0,"scale":1,"width":1},
                "npc":{"x":0.25,"y":0.755,"scale":1},
                "lyrics":{"x":0.2,"y":0.7,"scale":1},
                "policeStatus":{"x":0.025,"y":0.415,"scale":1},
                "policeRadio":{"x":0.38,"y":0.1,"scale":1}
            }}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_layout_scale_override_grows_the_box_and_the_type_together() {
        let layout = layout();
        let mut settings = Settings::default();
        let plain = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, Some(&layout));
        settings.subtitle_styles.blocks.dialogue.scale = Some(2.0);
        let scaled = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, Some(&layout));
        assert_eq!(scaled.bounds[2], plain.bounds[2] * 2);
        assert_eq!(scaled.bounds[3], plain.bounds[3] * 2);
        assert_eq!(scaled.font_size, plain.font_size * 2);
    }

    #[test]
    fn wrap_width_changes_the_line_and_leaves_the_height() {
        let layout = layout();
        let mut settings = Settings::default();
        let plain = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, Some(&layout));
        // 0.53 按 5% 一档收成 0.55，高度不动。
        settings.subtitle_styles.blocks.dialogue.wrap_width = Some(0.53);
        let wrapped = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, Some(&layout));
        assert_eq!(
            wrapped.bounds[2],
            (plain.bounds[2] as f64 * 0.55).round() as i32
        );
        assert_eq!(wrapped.bounds[3], plain.bounds[3]);
    }

    #[test]
    fn a_saved_free_rectangle_still_wins_over_scale() {
        let layout = layout();
        let mut settings = Settings::default();
        settings.subtitle_styles.blocks.dialogue.scale = Some(2.0);
        settings.subtitle_styles.blocks.dialogue.size = Some(crate::HudSize {
            width: 0.25,
            height: 0.10,
        });
        let panel = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, Some(&layout));
        assert_eq!(panel.bounds[2], 480);
        assert_eq!(panel.bounds[3], 108);
    }

    #[test]
    fn dragging_the_corner_changes_scale_and_the_edge_changes_wrap() {
        // 沿着盒子对角线拖过自身的宽和高，缩放加 1，并且不超过 200%。
        let grown = scale_after_drag(1.0, 840.0, 128.0, (840.0, 128.0));
        assert!((grown - 2.0).abs() < 1e-9, "{grown}");
        assert!((scale_after_drag(1.9, 840.0, 128.0, (840.0, 128.0)) - 2.0).abs() < 1e-9);
        assert!((scale_after_drag(0.6, -840.0, -128.0, (840.0, 128.0)) - 0.5).abs() < 1e-9);
        let wrap = wrap_after_drag(Module::Dialogue, 840.0, 1.0, 1.0, -0.47 * 840.0);
        assert!((wrap - 0.55).abs() < 1e-9, "{wrap}");
        // 歌词和警频没有换行宽度，拖右边不改这个数。
        assert!((wrap_after_drag(Module::Lyrics, 396.0, 1.0, 1.0, -100.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn upstream_appearance_defaults_follow_upstream_pixel_sizes_and_inks() {
        let mut settings = Settings::default();
        settings.subtitle_styles.police_card_style = crate::settings::PoliceCardStyle::Upstream;
        let status = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert_eq!(status.font_size, 18);
        assert_eq!(status.prefix_size, 17);
        assert_eq!(status.secondary_size, 15);
        assert_eq!(status.heading_size, 20);
        let radio = HudPanel::place(Module::PoliceRadio, [1920, 1080], &settings, None);
        assert_eq!(radio.font_size, 24);
        assert_eq!(radio.prefix_size, 24);
        assert_eq!(radio.secondary_size, 19);
        assert_eq!(
            Module::PoliceStatus.default_inks_for(true),
            [[196, 196, 196], [255, 255, 255]]
        );
        assert_eq!(
            Module::PoliceRadio.default_inks_for(true),
            [[145, 182, 223], [250, 250, 250]]
        );
        // 原版默认不与上游混淆。
        assert_eq!(
            Module::PoliceStatus.default_inks_for(false),
            Module::PoliceStatus.default_inks()
        );
        // 显式字号照常覆盖，未填的小字按同一正文比例推导。
        settings.subtitle_styles.blocks.police_status.text_size = Some(36);
        let scaled = HudPanel::place(Module::PoliceStatus, [1920, 1080], &settings, None);
        assert_eq!(scaled.font_size, 36);
        assert_eq!(scaled.prefix_size, 34);
        assert_eq!(scaled.secondary_size, 30);
        assert_eq!(scaled.heading_size, 40);
        // 上游警频的原文行按正文 × 19/24 四舍五入，与渲染端 UpstreamLook
        // 算出来的字号完全一致（30 × 19/24 = 23.75 → 24）。
        settings.subtitle_styles.blocks.police_radio.text_size = Some(30);
        let radio_scaled = HudPanel::place(Module::PoliceRadio, [1920, 1080], &settings, None);
        assert_eq!(radio_scaled.font_size, 30);
        assert_eq!(radio_scaled.prefix_size, 30);
        assert_eq!(radio_scaled.secondary_size, 24);
    }

    #[test]
    fn the_music_note_setting_reaches_the_rendered_panel() {
        let mut settings = Settings::default();
        let default = HudPanel::place(Module::Lyrics, [1920, 1080], &settings, None);
        assert_eq!(default.music_note, '♪');
        settings.subtitle_styles.blocks.lyrics.music_note = Some("♫".into());
        let custom = HudPanel::place(Module::Lyrics, [1920, 1080], &settings, None);
        assert_eq!(custom.music_note, '♫');
        // 填错的值按默认 ♪ 渲染。
        settings.subtitle_styles.blocks.lyrics.music_note = Some("too many".into());
        let fallback = HudPanel::place(Module::Lyrics, [1920, 1080], &settings, None);
        assert_eq!(fallback.music_note, '♪');
    }

    #[test]
    fn preview_design_width_maps_box_pixels_back_to_the_design_canvas() {
        // 288 高画布对应 1080p 设计稿时缩放约为 0.2667：128 画布像素 ≈ 480 设计像素。
        let scale = 288.0 / 1080.0;
        let design = preview_design_width(128, scale);
        assert!((design - 480.0).abs() < 0.5, "{design}");
        // 宽度翻倍，换算出的设计宽度也翻倍（预览框变宽会放宽上游排版上限）。
        let wider = preview_design_width(256, scale);
        assert!((wider - 960.0).abs() < 1.0, "{wider}");
        // 极端小的缩放不会除零或得到负数。
        assert!(preview_design_width(1, 0.0) >= 1.0);
    }

    #[test]
    fn upstream_preview_scale_fits_the_content_into_the_module_box() {
        let scale = 288.0 / 1080.0;
        // 内容比框小：按视口比例直出，与真实 HUD 完全一致。
        assert_eq!(
            upstream_preview_scale(scale, [512, 288], [100.0, 50.0]),
            scale
        );
        // 内容比框宽（3000 设计像素 × 0.2667 ≈ 800 画布像素 > 512）：缩到刚好塞进框里。
        let wide = upstream_preview_scale(scale, [512, 288], [3000.0, 100.0]);
        assert!((wide - 512.0 / 3000.0).abs() < 1e-6, "{wide}");
        // 内容比框高：按高度缩。
        let tall = upstream_preview_scale(scale, [512, 288], [100.0, 2000.0]);
        assert!((tall - 288.0 / 2000.0).abs() < 1e-6, "{tall}");
        // 极小画布仍保留原下限，避免上游绘制指令全部缩成 0。
        assert_eq!(
            upstream_preview_scale(0.01, [512, 288], [100.0, 50.0]),
            0.05
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placement {
    /// Pixels relative to the game client area's top-left corner.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Multiplier for typography and spacing on the 1920 × 1080 reference canvas.
    pub scale: f64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct HudLayout {
    version: f64,
    modules: Modules,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Modules {
    dialogue: ModuleConfig,
    npc: ModuleConfig,
    lyrics: ModuleConfig,
    police_status: ModuleConfig,
    police_radio: ModuleConfig,
}

#[derive(Debug, Deserialize, Serialize)]
struct ModuleConfig {
    x: f64,
    y: f64,
    scale: f64,
    #[serde(default = "default_width")]
    width: f64,
}

fn default_width() -> f64 {
    1.0
}

impl HudLayout {
    pub fn compact_lyrics(&self) -> bool {
        let lyrics = &self.modules.lyrics;
        lyrics.y >= 0.60 && (0.10..=0.65).contains(&lyrics.x)
    }

    /// A missing file is normal. A corrupt or unsupported file is reported to the caller.
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        Self::parse(&bytes).map(Some)
    }

    /// The same JSON the Veyra editor writes, so a layout can be shared or
    /// dropped into `GameSub/ui/hud-layout.json`.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn place(&self, module: Module, viewport_width: u32, viewport_height: u32) -> Placement {
        let (x, y, scale, wrap) = self.anchor(module);
        project(module, x, y, scale, wrap, viewport_width, viewport_height)
    }

    /// 用样式里拖过的缩放、换行或位置重算这一块。
    ///
    /// 已经存过自由矩形的仍走文件原样，矩形在后面整块盖掉。
    /// 只拖过位置时也重算，歌词进了底部那一带才会换成矮的一行。
    pub fn place_adjusted(
        &self,
        module: Module,
        viewport_width: u32,
        viewport_height: u32,
        block: &crate::BlockStyle,
    ) -> Placement {
        if block.size.is_some()
            || (block.scale.is_none() && block.wrap_width.is_none() && block.position.is_none())
        {
            return self.place(module, viewport_width, viewport_height);
        }
        let (file_x, file_y, file_scale, file_wrap) = self.anchor(module);
        let x = block.position.map(|position| position.x).unwrap_or(file_x);
        let y = block.position.map(|position| position.y).unwrap_or(file_y);
        project(
            module,
            x,
            y,
            block.scale.unwrap_or(file_scale),
            block.wrap_width.unwrap_or(file_wrap),
            viewport_width,
            viewport_height,
        )
    }

    /// 文件里这一块的锚点、缩放和换行宽度，还没按窗口缩放。
    pub fn anchor(&self, module: Module) -> (f64, f64, f64, f64) {
        let config = match module {
            Module::Dialogue => &self.modules.dialogue,
            Module::Npc => &self.modules.npc,
            Module::Lyrics => &self.modules.lyrics,
            Module::PoliceStatus => &self.modules.police_status,
            Module::PoliceRadio => &self.modules.police_radio,
        };
        (config.x, config.y, config.scale, config.width)
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("界面布局文件超过 16 KB 上限。".into());
        }
        let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        let config: Self = serde_json::from_slice(body)?;
        if config.version != 1.0 {
            return Err(format!("不支持的界面布局文件版本：{}", config.version).into());
        }
        Ok(config)
    }
}

/// 模块在 1920×1080 上的名义尺寸。歌词锚点落在底部那一带时换成矮的一行。
/// 分类用拖动前的锚点，不先夹进画面。
pub fn footprint(module: Module, x: f64, y: f64) -> (f64, f64) {
    match module {
        Module::Dialogue | Module::Npc => (840.0, 128.0),
        Module::Lyrics if y >= 0.60 && (0.10..=0.65).contains(&x) => (840.0, 96.0),
        Module::Lyrics => (396.0, 420.0),
        Module::PoliceStatus => (300.0, 568.0),
        Module::PoliceRadio => (620.0, 324.0),
    }
}

/// 角落拖动之后的缩放。位移按名义宽高投影到对角线上，结果限制在 50% 到 200%。
pub fn scale_after_drag(start: f64, dx: f64, dy: f64, footprint: (f64, f64)) -> f64 {
    let (width, height) = footprint;
    let denom = width * width + height * height;
    let delta = if denom > 0.0 {
        (dx * width + dy * height) / denom
    } else {
        0.0
    };
    (start + delta).clamp(0.5, 2.0)
}

/// 右边拖动之后的换行宽度。只有电台和路人会变，并且收成 5% 一档。
pub fn wrap_after_drag(module: Module, nominal: f64, scale: f64, start: f64, dx: f64) -> f64 {
    if !matches!(module, Module::Dialogue | Module::Npc) {
        return start;
    }
    let scale = scale.clamp(0.5, 2.0);
    let step = if nominal * scale == 0.0 {
        0.0
    } else {
        dx / (nominal * scale)
    };
    quantize_wrap(nominal, scale, start + step)
}

fn quantize_wrap(nominal: f64, scale: f64, requested: f64) -> f64 {
    let scale = scale.clamp(0.5, 2.0);
    // 下限 10 档（约 50% 宽）不能高于上限：nominal 很大时上限会掉到 10 以下，
    // clamp 会 panic（布局编辑器拖动时才会遇到，同样不能打死线程）。
    let max_steps = (DESIGN_WIDTH / (nominal * scale) * 20.0).floor().min(30.0).max(10.0);
    (requested * 20.0).round().clamp(10.0, max_steps) / 20.0
}

fn project(
    module: Module,
    x: f64,
    y: f64,
    scale: f64,
    wrap: f64,
    viewport_width: u32,
    viewport_height: u32,
) -> Placement {
    let scale = scale.clamp(0.5, 2.0);
    let (nominal_width, nominal_height) = footprint(module, x, y);
    let width = if matches!(module, Module::Dialogue | Module::Npc) {
        nominal_width * quantize_wrap(nominal_width, scale, wrap)
    } else {
        nominal_width
    };
    let view_width = f64::from(viewport_width);
    let view_height = f64::from(viewport_height);
    let fit = (view_width / DESIGN_WIDTH).min(view_height / DESIGN_HEIGHT);
    let scale_in_view = scale * fit;
    let width_in_view = width * scale_in_view;
    let height_in_view = nominal_height * scale_in_view;
    // 锚点按 1920×1080 夹住，再投到实际窗口。放不下的部分裁到客户区里。
    let x = x.clamp(0.0, (1.0 - width * scale / DESIGN_WIDTH).max(0.0)) * view_width;
    let y = y.clamp(0.0, (1.0 - nominal_height * scale / DESIGN_HEIGHT).max(0.0)) * view_height;
    Placement {
        x,
        y,
        width: width_in_view.min((view_width - x).max(0.0)),
        height: height_in_view.min((view_height - y).max(0.0)),
        scale: scale_in_view,
    }
}
