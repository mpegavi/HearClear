use crate::{
    hotkey::{Hotkey, CHANNEL_HOTKEYS, OPEN_SETTINGS, TOGGLE_SUBTITLES},
    hud_layout::{HudLayout, Module},
    radio::Channel,
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Display {
    Translation,
    Source,
    Bilingual,
}

/// How far the NPC channel (passers-by and phone calls) may go beyond what it
/// can actually recognise.
///
/// `Completion` keeps the upstream behaviour: when a window is unrecognised but
/// sound starts right after a known line, the catalog's reply is shown as a
/// prediction. `Precision` drops that guess and shows only lines backed by a
/// real match, so a conversation can leave gaps instead of inventing a reply.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NpcMode {
    #[default]
    Completion,
    Precision,
}

/// 聊天式字幕历史在停顿后的处理方式（`subtitle_styles.caption_history`）。
///
/// `Clear` 是原有行为：当前句 hold 到期时历史一起清空、字幕窗口隐藏。
/// `Keep` 在当前句到期后继续显示历史旧句（仍为 75% 亮度），直到保留超时
/// （`caption_timing::HISTORY_KEEP_SECONDS`）仍没有新句才清空。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptionHistory {
    #[default]
    Clear,
    Keep,
}

impl CaptionHistory {
    /// 停顿后是否继续保留历史旧句。
    pub fn keeps_history(self) -> bool {
        self == Self::Keep
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Channels {
    pub radio: bool,
    pub music: bool,
    pub npc: bool,
    pub police: bool,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            radio: true,
            music: true,
            npc: true,
            police: true,
        }
    }
}

impl Channels {
    #[cfg(windows)]
    pub(crate) const HIDDEN: Self = Self {
        radio: false,
        music: false,
        npc: false,
        police: false,
    };

    pub fn enabled(self, channel: Channel) -> bool {
        match channel {
            Channel::Radio => self.radio,
            Channel::Music => self.music,
            Channel::Npc => self.npc,
            Channel::Police => self.police,
        }
    }

    pub fn mask(self) -> u8 {
        Channel::ALL.into_iter().fold(0, |mask, ch| {
            mask | (u8::from(self.enabled(ch)) << ch as usize)
        })
    }

    #[cfg(windows)]
    pub(crate) fn toggle(&mut self, channel: Channel) -> bool {
        let visible = match channel {
            Channel::Radio => &mut self.radio,
            Channel::Music => &mut self.music,
            Channel::Npc => &mut self.npc,
            Channel::Police => &mut self.police,
        };
        *visible = !*visible;
        *visible
    }
}

pub const MAX_SUBTITLE_OFFSET_MS: i32 = 5000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<Display>,
    pub offset_ms: i32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricsPosition {
    #[default]
    FollowLayout,
    Left,
    Right,
    Top,
    Bottom,
}

impl LyricsPosition {
    pub fn compact(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Where the game's own subtitle band is assumed to sit, so HearClear's dialogue
/// can be anchored relative to it (upstream `GameSubLayout.h` `GameSubPosition`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitlePosition {
    /// Below the reserved band (HearClear's original fixed slot).
    #[default]
    Below,
    /// Near the top of the frame, above everything (`first = y + .08h`).
    Top,
    /// Just above the reserved official band.
    AboveOfficial,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoliceDisplay {
    RadioOnly,
    #[default]
    RadioAndCard,
    CardOnly,
}

/// 警情与警频整套外观：默认的 HearClear 原版（常驻文字卡＋原版警频），
/// 或上游 Veyra（动态状态卡＋上游警频字幕条）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoliceCardStyle {
    #[default]
    Persistent,
    Upstream,
}

impl PoliceCardStyle {
    /// 原版的「显示条数」「多条最多保留」只控制原版警频；上游 Veyra 警频按
    /// 上游算法的并发结果直接进字幕栈（最多三行），不读取这两个设置。
    pub fn uses_feed_line_settings(self) -> bool {
        self == Self::Persistent
    }
}

#[cfg(any(windows, test))]
impl PoliceDisplay {
    pub(crate) fn shows_radio(self) -> bool {
        self != Self::CardOnly
    }

    pub(crate) fn shows_card(self) -> bool {
        self != Self::RadioOnly
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoliceFeedMode {
    Latest,
    #[default]
    Recent,
}

/// 警频什么时候显示。
///
/// 参考实现的闸门是「没有通缉星级就当作环境警情不显示」；但案发后的第一声警频
/// 往往在星级涨上来之前就播了。新版默认跟上游 `caption_trigger = auto` 一样：
/// 无星时按警频接收器可听性（所乘车辆的警用前台、附近车辆/行人的空间接收器）
/// 决定显示；另外保留「只在追捕期间」和「总是显示」两档。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoliceTrigger {
    /// 有星 / 追捕 / 闪星时显示；无星时只有确认听到（接收器可听）的警频才显示。
    #[default]
    Auto,
    /// 只在追捕期间显示；与玩家无关的环境警情不显示。
    WantedOnly,
    /// 一直显示警频，包括城里各处与玩家无关的环境警情。
    Always,
}
/// 字号下限与上限。按 1080p 的像素算：8 px 是还能认出笔画的极限（再小就只是
/// 一团光），80 px 已经占掉屏幕高度的十三分之一。上下限都收紧到"真能看"的范围，
/// 免得存进一个渲染端要再改一次的数值。
pub const MIN_FONT_SIZE: i32 = 8;
/// 真正画到屏幕上的最小字号。和设置界面的下限是同一个数：界面允许填多少，
/// 渲染端就按多少画，不再偷偷抬到另一个值。
pub const MIN_RENDERED_FONT_SIZE: i32 = MIN_FONT_SIZE;
pub const MAX_FONT_SIZE: i32 = 80;
pub const FONT_SIZE_RANGE: std::ops::RangeInclusive<i32> = MIN_FONT_SIZE..=MAX_FONT_SIZE;
/// 上游 Veyra 警频字幕栈的物理行数上限（`visibleCaptionInputs.slice(0, 3)`）。
/// 这是显示栈容量，不是「显示条数」设置：上游算法同时产出主/副两条并发警频时
/// 两条都要能各自成行。
pub const MAX_UPSTREAM_CAPTION_LINES: usize = 3;
pub const MIN_POLICE_RECENT_LINES: u8 = 1;
pub const DEFAULT_POLICE_RECENT_LINES: u8 = 6;
pub const MAX_POLICE_RECENT_LINES: u8 = 10;
pub const MAX_NPC_NEARBY_LINES: u8 = 3;
pub const MIN_NPC_MAX_LINES: u8 = 1;
pub const MAX_NPC_MAX_LINES: u8 = 6;

fn default_npc_max_lines() -> u8 {
    2
}

fn default_npc_nearby_lines() -> u8 {
    3
}
pub const DEFAULT_POLICE_IDLE_SECONDS: u8 = 45;
pub const POLICE_IDLE_SECONDS_RANGE: std::ops::RangeInclusive<u8> = 10..=90;
/// 警情卡正文字号的百分比。卡片的所有尺寸都从字号派生，所以一个比例就够。
pub const DEFAULT_POLICE_CARD_SCALE: u8 = 100;
pub const POLICE_CARD_SCALE_RANGE: std::ops::RangeInclusive<u8> = 30..=250;
/// 警情卡宽度（1080p 设计基准的像素）。默认 360（方案定稿由 320 加宽），可配 260–420，
/// 同一设置下固定；一旦用户在布局里固定了模块尺寸，以用户固定值为准。
pub const DEFAULT_POLICE_CARD_WIDTH: u16 = 360;
pub const POLICE_CARD_WIDTH_RANGE: std::ops::RangeInclusive<u16> = 260..=420;
const BOTTOM_MARGIN_RANGE: std::ops::RangeInclusive<f64> = 0.02..=0.45;

/// 警情寿命覆盖文件只能是配置目录里的一个普通 `.json` 文件名：不能带路径、
/// 不能是隐藏文件、也不能指向配置目录之外，免得插件去读别处的文件。
pub fn lifecycle_override_name_ok(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return true;
    }
    if name.len() > 64 {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains(':') {
        return false;
    }
    if name.starts_with('.') {
        return false;
    }
    name.ends_with(".json")
}
/// 警频播报默认前移（毫秒）。识别有半拍延迟，前移锚点把它抵消。
pub const DEFAULT_POLICE_OFFSET_MS: i32 = 1200;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricsMode {
    Scroll,
    SingleLine,
}

pub const DEFAULT_FONT_FAMILY: &str = "Microsoft YaHei UI";
pub const AUTO_FONT_FAMILY: &str = "自动（中英分开）";
/// 音乐歌词两侧的默认音符：单个八分音符 ♪（U+266A）。
pub const DEFAULT_MUSIC_NOTE: char = '♪';

/// 解析音乐音符设置：必须是单个非空白、非控制字符（增补平面字符如 🎵 也算一个）。
pub fn parse_music_note(value: &str) -> Option<char> {
    let value = value.trim();
    let mut chars = value.chars();
    let note = chars.next()?;
    (chars.next().is_none() && !note.is_whitespace() && !note.is_control()).then_some(note)
}
/// 随包分发的思源黑体。五个区域默认都用它；混排里的英文与数字由渲染端
/// 换用同一包里的 Roboto Condensed（见 `RECOMMENDED_LATIN_FONT_FAMILY`），
/// 所以钉住这一款字体不会把英文变成宽字距的汉字字形。
pub const RECOMMENDED_FONT_FAMILY: &str = "Source Han Sans SC";
pub const RECOMMENDED_LATIN_FONT_FAMILY: &str = "Roboto Condensed";
pub const LETTER_SPACING_RANGE: std::ops::RangeInclusive<i32> = -2..=12;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct HudPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct HudSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct InkStyle {
    pub color: Option<[u8; 3]>,
    pub opacity: u8,
}

impl Default for InkStyle {
    fn default() -> Self {
        Self {
            color: None,
            opacity: 100,
        }
    }
}

/// 把 `InkStyle::opacity`（百分比）乘到 alpha 上，四舍五入。
pub fn scale_opacity(opacity: u8, alpha: u8) -> u8 {
    ((u16::from(opacity) * u16::from(alpha) + 50) / 100).min(255) as u8
}

/// 方案 V2 §8.3：调色板里写的是 sRGB（`#RRGGBB`），而 GDI 的 32 位位图是 BGRA。
/// 这个函数是**唯一**的转换边界；不要改 `InkStyle::bgra` 的既有契约，
/// 否则用户自定义颜色会跟着被反转一次。
pub fn police_palette_rgb_to_bgra(rgb: [u8; 3], alpha: u8) -> [u8; 4] {
    let [r, g, b] = rgb;
    [b, g, r, alpha]
}

impl InkStyle {
    /// 已知的 RGB 兜底色；用户没设颜色时走 `police_palette_rgb_to_bgra`，
    /// 设了就按用户颜色（`InkStyle::bgra` 内部会做 R/B 交换）。
    pub fn police_ink(self, rgb: [u8; 3], alpha: u8) -> [u8; 4] {
        match self.color {
            Some(_) => self.bgra(rgb, alpha),
            // D19：走调色板时也必须乘用户的整体不透明度，否则「没自定义颜色」
            // 反而比「自定义过颜色」更亮，透明度滑杆在默认外观下完全失灵。
            None => police_palette_rgb_to_bgra(rgb, scale_opacity(self.opacity, alpha)),
        }
    }

    pub fn bgra(self, fallback: [u8; 3], opacity: u8) -> [u8; 4] {
        let [b, g, r] = self.color.map_or(fallback, |[r, g, b]| [b, g, r]);
        [
            b,
            g,
            r,
            ((u16::from(self.opacity) * u16::from(opacity) + 50) / 100) as u8,
        ]
    }

    /// 用指定颜色（忽略设置里选的颜色），只沿用设置的不透明度。
    /// 用于「按角色着色」这类覆盖默认配色的可选项。
    pub fn bgra_fixed(self, rgb: [u8; 3], opacity: u8) -> [u8; 4] {
        let [r, g, b] = rgb;
        [
            b,
            g,
            r,
            ((u16::from(self.opacity) * u16::from(opacity) + 50) / 100) as u8,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlockPaint {
    pub prefix: InkStyle,
    pub body: InkStyle,
    pub prefix_size: Option<i32>,
}

impl BlockPaint {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlockStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_size: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary_text_size: Option<i32>,
    /// 警情卡标题的字号。留空时标题按正文字号自动排版（原版外观正文 × 8/7，
    /// 上游外观正文 × 20/18），填了就以填的为准，卡片上每一处文字于是都各有各的入口。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_text_size: Option<i32>,
    #[serde(skip_serializing_if = "is_zero")]
    pub letter_spacing: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<HudPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<HudSize>,
    /// 布局文件上的整块缩放，0.5 到 2。有自由矩形时仍以矩形为准。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// 放不下时是否自动缩字。默认关：关掉后字号严格等于设定的值，
    /// 多了就换行或分页，这样不同区域填同一个数字就是同一个字。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fit_text: Option<bool>,
    /// 电台和路人的换行宽度，相对模块名义宽度，按 5% 一档。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrap_width: Option<f64>,
    /// 音乐歌词两侧的音符字符（单个字符，默认 ♪）。只有歌词 block 使用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_note: Option<String>,
    #[serde(skip_serializing_if = "BlockPaint::is_default")]
    pub paint: BlockPaint,
}

fn is_zero(value: &i32) -> bool {
    *value == 0
}

impl Default for BlockStyle {
    /// 新装与「恢复默认」用的排版：字体直接写死成随包分发的思源黑体，
    /// 字号、颜色、位置都留空（按 1080p 与各区域的名义尺寸推导）。
    fn default() -> Self {
        Self {
            font_family: Some(RECOMMENDED_FONT_FAMILY.into()),
            text_size: None,
            secondary_text_size: None,
            heading_text_size: None,
            letter_spacing: 0,
            position: None,
            size: None,
            scale: None,
            fit_text: None,
            wrap_width: None,
            music_note: None,
            paint: BlockPaint::default(),
        }
    }
}

impl BlockStyle {
    pub fn fit_text(&self) -> bool {
        self.fit_text.unwrap_or(false)
    }

    pub fn font_family(&self) -> &str {
        self.font_family.as_deref().unwrap_or(AUTO_FONT_FAMILY)
    }

    /// 音乐歌词两侧的音符字符；未设置或填错的旧值回退到默认 ♪，渲染不会因缺字崩。
    pub fn music_note(&self) -> char {
        self.music_note
            .as_deref()
            .and_then(parse_music_note)
            .unwrap_or(DEFAULT_MUSIC_NOTE)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct BlockStyles {
    pub dialogue: BlockStyle,
    pub npc: BlockStyle,
    pub lyrics: BlockStyle,
    pub police_radio: BlockStyle,
    pub police_status: BlockStyle,
}

impl BlockStyles {
    pub fn get(&self, module: Module) -> &BlockStyle {
        match module {
            Module::Dialogue => &self.dialogue,
            Module::Npc => &self.npc,
            Module::Lyrics => &self.lyrics,
            Module::PoliceRadio => &self.police_radio,
            Module::PoliceStatus => &self.police_status,
        }
    }

    pub fn get_mut(&mut self, module: Module) -> &mut BlockStyle {
        match module {
            Module::Dialogue => &mut self.dialogue,
            Module::Npc => &mut self.npc,
            Module::Lyrics => &mut self.lyrics,
            Module::PoliceRadio => &mut self.police_radio,
            Module::PoliceStatus => &mut self.police_status,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubtitleStyles {
    pub radio: ChannelStyle,
    pub music: ChannelStyle,
    pub npc: ChannelStyle,
    pub police: ChannelStyle,
    pub lyrics_position: LyricsPosition,
    /// 对白字幕相对官方字幕带的位置（Top / 官方上方 / 官方下方）。
    pub subtitle_position: SubtitlePosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics_size: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics_mode: Option<LyricsMode>,
    pub blocks: BlockStyles,
    pub police_display: PoliceDisplay,
    /// 警频什么时候显示：只在追捕期间（默认），还是连环境警情一起显示。
    pub police_trigger: PoliceTrigger,
    /// 警情与警频外观，默认保留 HearClear 原版（常驻文字卡与警频）。
    pub police_card_style: PoliceCardStyle,
    pub police_feed: PoliceFeedMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_recent_lines: Option<u8>,
    /// 旧配置的兼容字段（秒，10–90）：警情卡当前不分页，该值不再影响
    /// 显示结果，仅保留读写兼容与校验范围；真正的寿命由事实生命周期规则
    /// 与 `police_lifecycle.json` 决定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_idle_seconds: Option<u8>,
    /// 旧配置的兼容字段：警情卡正文字号的百分比（30–250）。只有在外观页
    /// 没给警情卡单独设正文字号时才生效；设了绝对字号就以它为准。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_card_scale: Option<u8>,
    /// 警情卡宽度（1080p 基准像素，260–420，默认 360）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_card_width: Option<u16>,
    /// 静态警频的说话人标签是否按角色着色（调度中心/空中支援/军方等各一色）。
    /// 默认关闭：统一用设置里的「标题/标签」颜色。只作用于静态警频。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_role_colors: Option<bool>,
    /// 可选的报警情寿命覆盖文件（`police_lifecycle.json`），相对配置目录。
    /// 读不出来或条目非法时逐条跳过并告警，不影响启动。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub police_lifecycle: Option<String>,
    /// 聊天式字幕历史在停顿后的处理：`clear`（默认）立即清空，`keep` 保留到超时。
    pub caption_history: CaptionHistory,
}

impl Default for SubtitleStyles {
    fn default() -> Self {
        Self {
            radio: ChannelStyle::default(),
            music: ChannelStyle::default(),
            npc: ChannelStyle::default(),
            // 警频默认前移 1.2 s：识别本身有半拍延迟，把字幕锚点前移抵消它，
            // 让警官「说的话」和屏幕上的字基本同时到。其余频道维持 0。
            police: ChannelStyle {
                display: None,
                offset_ms: DEFAULT_POLICE_OFFSET_MS,
            },
            lyrics_position: LyricsPosition::default(),
            subtitle_position: SubtitlePosition::default(),
            lyrics_size: None,
            lyrics_mode: None,
            blocks: BlockStyles::default(),
            police_display: PoliceDisplay::default(),
            police_trigger: PoliceTrigger::default(),
            police_card_style: PoliceCardStyle::default(),
            police_feed: PoliceFeedMode::default(),
            police_recent_lines: None,
            police_role_colors: None,
            police_idle_seconds: None,
            police_card_scale: None,
            police_card_width: None,
            police_lifecycle: None,
            caption_history: CaptionHistory::default(),
        }
    }
}

/// 警情与警频的全局外观：外观样式、播报模式、保留条数、显示内容、寿命。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoliceStyleKey {
    pub card_style: PoliceCardStyle,
    pub feed: PoliceFeedMode,
    pub recent_lines: u8,
    pub display: PoliceDisplay,
    pub trigger: PoliceTrigger,
    pub idle_seconds: u8,
}

/// 位置预览里「这块区域画什么」用的样式指纹。
///
/// 只收**会改变这块区域画面**的样式：字体族、字间距、显示模式、歌词模式、
/// 警情与警频的全局外观。字号、颜色、行距这些已经进了面板本身
/// （`HudPanel::content`）。
///
/// **位置与尺寸不在里面**：它们只决定「画到哪、框多大」，不影响「画什么」。
/// 位置预览的缓存键用它，于是换位置不重排文字（DirectWrite 排版很贵），
/// 拖动才顺；改高度、缩放、改换行宽度仍然会重排。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleStyleKey {
    /// 这块区域用的字体族。
    pub font_family: String,
    /// 未经缩放的原始字间距（上游警频那条路径用的是原始值）。
    pub letter_spacing: i32,
    /// 这块区域使用的显示模式（单语 / 原文 / 双语）。
    pub display: Display,
    /// 歌词呈现模式（滚动 / 单行）。
    pub lyrics_mode: LyricsMode,
    /// 警情与警频的全局外观（只对警情卡与警频两块有意义）。
    pub police: PoliceStyleKey,
}

impl Settings {
    /// 位置预览用：这块区域「画什么」的样式指纹（位置与尺寸除外）。
    pub fn module_style_key(&self, module: Module, layout: Option<&HudLayout>) -> ModuleStyleKey {
        let channel = match module {
            Module::Dialogue => Channel::Radio,
            Module::Lyrics => Channel::Music,
            Module::Npc => Channel::Npc,
            Module::PoliceRadio | Module::PoliceStatus => Channel::Police,
        };
        let block = self.subtitle_styles.blocks.get(module);
        ModuleStyleKey {
            font_family: block.font_family().to_owned(),
            letter_spacing: block.letter_spacing,
            display: self.channel_display(channel),
            lyrics_mode: self.subtitle_styles.lyrics_mode(layout),
            police: PoliceStyleKey {
                card_style: self.subtitle_styles.police_card_style,
                feed: self.subtitle_styles.police_feed,
                recent_lines: self.subtitle_styles.recent_police_lines(),
                display: self.subtitle_styles.police_display,
                trigger: self.subtitle_styles.police_trigger,
                idle_seconds: self.subtitle_styles.police_idle_seconds(),
            },
        }
    }
}

impl SubtitleStyles {
    pub fn recent_police_lines(&self) -> u8 {
        self.police_recent_lines
            .unwrap_or(DEFAULT_POLICE_RECENT_LINES)
    }

    /// 上游 Veyra 警频送入字幕栈的条数上限：固定为上游字幕栈容量（三行），
    /// 与「显示条数」「多条最多保留」无关。
    pub fn upstream_feed_limit(&self) -> usize {
        MAX_UPSTREAM_CAPTION_LINES
    }

    pub fn police_idle_seconds(&self) -> u8 {
        self.police_idle_seconds
            .unwrap_or(DEFAULT_POLICE_IDLE_SECONDS)
    }

    /// 警情卡正文字号百分比，`100` 表示和现在一样大。
    pub fn police_card_scale(&self) -> u8 {
        self.police_card_scale.unwrap_or(DEFAULT_POLICE_CARD_SCALE)
    }

    /// 警情卡宽度（1080p 基准像素）。
    pub fn police_card_width(&self) -> u16 {
        self.police_card_width.unwrap_or(DEFAULT_POLICE_CARD_WIDTH)
    }

    /// 静态警频的说话人标签是否按角色着色；默认 false（统一用「标题/标签」颜色）。
    pub fn police_role_colors(&self) -> bool {
        self.police_role_colors.unwrap_or(false)
    }

    /// 可选的寿命覆盖文件名（相对配置目录），没配或者写得不安全就是 `None`。
    pub fn police_lifecycle(&self) -> Option<&str> {
        self.police_lifecycle
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty() && lifecycle_override_name_ok(name))
    }

    pub fn channel(&self, channel: Channel) -> ChannelStyle {
        match channel {
            Channel::Radio => self.radio,
            Channel::Music => self.music,
            Channel::Npc => self.npc,
            Channel::Police => self.police,
        }
    }

    pub fn lyrics_mode(&self, layout: Option<&HudLayout>) -> LyricsMode {
        self.lyrics_mode.unwrap_or_else(|| {
            let compact = self.lyrics_position.compact()
                || (self.lyrics_position == LyricsPosition::FollowLayout
                    && layout.is_some_and(HudLayout::compact_lyrics));
            if compact {
                LyricsMode::SingleLine
            } else {
                LyricsMode::Scroll
            }
        })
    }
}

fn default_true() -> bool {
    true
}

fn default_ui_language() -> String {
    "auto".to_owned()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub resource_dir: PathBuf,
    /// 字幕数据库语言（上游语言包的 locale，如 zh-Hans / zh-Hant / ko / ru）。
    pub language: String,
    /// 设置程序界面语言：`auto`（跟随系统）、`zh-Hans` 或 `en`。
    #[serde(default = "default_ui_language")]
    pub ui_language: String,
    pub display: Display,
    pub text_size: i32,
    pub bottom_margin: f64,
    pub show_subtitles: bool,
    pub channels: Channels,
    pub subtitle_styles: SubtitleStyles,
    pub steady_lyrics: bool,
    /// 左右声道差超过 8 dB 时隐藏电台、播客和歌词。关掉后识别进度不变，只是不再藏。
    pub media_stereo_filter: bool,
    /// 路人/电话字幕：`completion` 允许按对话目录补全下一句，`precision` 只显示
    /// 有音频依据的句子（可能漏句，但不会凭空多出一句）。
    #[serde(default)]
    pub npc_mode: NpcMode,
    /// 补全模式下是否额外做一次「首句探测」（实验开关，默认关闭）。
    ///
    /// 旧配置没有这个字段时按 `false` 读取，不改变既有行为。只有
    /// `npc_mode == completion` 时才有意义：`precision` 一直保留原有的
    /// 首句探测策略，这个开关对它是空操作。
    #[serde(default)]
    pub npc_completion_startup: bool,
    /// NPC 次行同时显示附近其他说话人的条数（0 关闭，最多 3）。
    #[serde(default = "default_npc_nearby_lines")]
    pub npc_nearby_lines: u8,
    /// NPC 字幕最多显示几行（主行 + 其他对话组 + 历史句），默认 2。
    #[serde(default = "default_npc_max_lines")]
    pub npc_max_lines: u8,
    /// 安装 ViceHook 时是否读取游戏状态（通缉星级等）。实验开关，默认关闭；
    /// 只在检测到可用的 ViceHook 时生效，没有或读不到时自动退回纯音频识别。
    #[serde(default)]
    pub game_data: bool,
    /// 游戏内获取不可用时是否回退到声纹识别（默认开）。关掉＝只用游戏内获取。
    #[serde(default = "default_true")]
    pub fingerprint_fallback: bool,
    pub settings_hotkey: Option<Hotkey>,
    pub toggle_hotkey: Option<Hotkey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_hotkeys: Option<[Option<Hotkey>; Channel::ALL.len()]>,
    pub use_custom_layout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hud_layout_file: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resource_dir: PathBuf::from("GameSub"),
            language: "zh-Hans".into(),
            ui_language: default_ui_language(),
            display: Display::Translation,
            text_size: 30,
            bottom_margin: 0.15,
            show_subtitles: true,
            channels: Channels::default(),
            subtitle_styles: SubtitleStyles::default(),
            steady_lyrics: false,
            media_stereo_filter: true,
            npc_mode: NpcMode::default(),
            npc_completion_startup: false,
            npc_nearby_lines: default_npc_nearby_lines(),
            npc_max_lines: default_npc_max_lines(),
            game_data: false,
            fingerprint_fallback: true,
            settings_hotkey: Some(OPEN_SETTINGS),
            toggle_hotkey: Some(TOGGLE_SUBTITLES),
            channel_hotkeys: None,
            // Existing installs automatically use hud-layout.json when present.
            use_custom_layout: true,
            hud_layout_file: None,
        }
    }
}

impl Settings {
    pub fn read(path: &Path) -> Result<Self> {
        let mut settings: Self = if path.try_exists()? {
            crate::library::read_json(path)?
        } else {
            Self::default()
        };
        // 上下限收紧过两次（1000 → 80、13 → 8）。老配置文件里的数值越界时
        // 夹回范围，而不是让整份设置读不出来。
        settings.clamp_font_sizes();
        settings.clamp_legacy_fields();
        settings.validate()?;
        Ok(settings)
    }

    /// 把旧配置里越界、设置窗口里又没有入口的字段夹回合法范围（警情卡旧翻页时长、
    /// 旧整卡百分比、距底部比例）。这些值用户已经改不了，直接报错会让整份设置
    /// 连同其它页面都打不开；保存仍然严格校验。
    fn clamp_legacy_fields(&mut self) {
        if let Some(seconds) = self.subtitle_styles.police_idle_seconds.as_mut() {
            *seconds = (*seconds).clamp(
                *POLICE_IDLE_SECONDS_RANGE.start(),
                *POLICE_IDLE_SECONDS_RANGE.end(),
            );
        }
        if let Some(scale) = self.subtitle_styles.police_card_scale.as_mut() {
            *scale = (*scale).clamp(
                *POLICE_CARD_SCALE_RANGE.start(),
                *POLICE_CARD_SCALE_RANGE.end(),
            );
        }
        if let Some(lines) = self.subtitle_styles.police_recent_lines.as_mut() {
            *lines = (*lines).clamp(MIN_POLICE_RECENT_LINES, MAX_POLICE_RECENT_LINES);
        }
        self.npc_nearby_lines = self.npc_nearby_lines.min(MAX_NPC_NEARBY_LINES);
        self.npc_max_lines = self
            .npc_max_lines
            .clamp(MIN_NPC_MAX_LINES, MAX_NPC_MAX_LINES);
        if self.bottom_margin.is_finite() {
            self.bottom_margin = self
                .bottom_margin
                .clamp(*BOTTOM_MARGIN_RANGE.start(), *BOTTOM_MARGIN_RANGE.end());
        } else {
            self.bottom_margin = Settings::default().bottom_margin;
        }
    }

    /// 把越界的字号夹回 `MIN_FONT_SIZE..=MAX_FONT_SIZE`。只在读取旧配置时用，
    /// 保存仍然严格校验，界面上填错仍然会报错。
    fn clamp_font_sizes(&mut self) {
        let clamp = |size: &mut i32| *size = (*size).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        clamp(&mut self.text_size);
        if let Some(size) = self.subtitle_styles.lyrics_size.as_mut() {
            clamp(size);
        }
        for module in Module::ALL {
            let block = self.subtitle_styles.blocks.get_mut(module);
            if let Some(size) = block.text_size.as_mut() {
                clamp(size);
            }
            if let Some(size) = block.secondary_text_size.as_mut() {
                clamp(size);
            }
            if let Some(size) = block.heading_text_size.as_mut() {
                clamp(size);
            }
            if let Some(size) = block.paint.prefix_size.as_mut() {
                clamp(size);
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), timestamp));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let write = (|| -> Result<()> {
            serde_json::to_writer_pretty(&mut file, self)?;
            writeln!(file)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        let result = write.and_then(|()| fs::rename(&temporary, path).map_err(Into::into));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    pub fn channel_display(&self, channel: Channel) -> Display {
        self.subtitle_styles
            .channel(channel)
            .display
            .unwrap_or(self.display)
    }

    pub fn channel_hotkeys(&self) -> [Option<Hotkey>; Channel::ALL.len()] {
        self.channel_hotkeys.unwrap_or_else(|| {
            // Older files can already use a number shortcut for a global action.
            CHANNEL_HOTKEYS.map(|key| {
                key.filter(|&key| {
                    Some(key) != self.settings_hotkey && Some(key) != self.toggle_hotkey
                })
            })
        })
    }

    pub fn resource_root(&self, directory: &Path) -> PathBuf {
        directory.join(&self.resource_dir)
    }

    /// Resolve the selected layout or discover the two supported default locations.
    pub fn layout_path(&self, directory: &Path) -> Result<Option<PathBuf>> {
        if let Some(path) = &self.hud_layout_file {
            return Ok(Some(directory.join(path)));
        }
        for path in [
            directory.join("hud-layout.json"),
            self.resource_root(directory).join("ui/hud-layout.json"),
        ] {
            if path.try_exists()? {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    /// Check a newly selected layout before a settings window makes it active.
    pub fn load_hud_layout(&self, directory: &Path) -> Result<Option<HudLayout>> {
        let Some(path) = self.layout_path(directory)? else {
            return Ok(None);
        };
        let layout =
            HudLayout::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if layout.is_none() && self.hud_layout_file.is_some() {
            return Err(format!("HUD layout file not found: {}", path.display()).into());
        }
        Ok(layout)
    }

    fn validate(&self) -> Result<()> {
        if !crate::library::valid_locale(&self.language) {
            return Err("数据库语言格式无效。".into());
        }
        if !matches!(self.ui_language.as_str(), "auto" | "zh-Hans" | "en") {
            return Err("界面语言请选跟随系统、简体中文或 English。".into());
        }
        if !FONT_SIZE_RANGE.contains(&self.text_size) {
            return Err(
                format!("字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。").into(),
            );
        }
        if self
            .subtitle_styles
            .lyrics_size
            .is_some_and(|size| !FONT_SIZE_RANGE.contains(&size))
        {
            return Err(
                format!("歌词字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。").into(),
            );
        }
        for module in Module::ALL {
            let style = self.subtitle_styles.blocks.get(module);
            if style
                .text_size
                .is_some_and(|size| !FONT_SIZE_RANGE.contains(&size))
            {
                return Err(format!(
                    "各区域字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。"
                )
                .into());
            }
            if !LETTER_SPACING_RANGE.contains(&style.letter_spacing) {
                return Err("字间距请输入 -2 到 12 之间的整数。".into());
            }
            if style
                .secondary_text_size
                .is_some_and(|size| !FONT_SIZE_RANGE.contains(&size))
            {
                return Err(format!(
                    "副文字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。"
                )
                .into());
            }
            if style
                .paint
                .prefix_size
                .is_some_and(|size| !FONT_SIZE_RANGE.contains(&size))
            {
                return Err(format!(
                    "前缀字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。"
                )
                .into());
            }
            if style
                .heading_text_size
                .is_some_and(|size| !FONT_SIZE_RANGE.contains(&size))
            {
                return Err(format!(
                    "标题字号请输入 {MIN_FONT_SIZE} 到 {MAX_FONT_SIZE} 之间的整数。"
                )
                .into());
            }
            if style.paint.prefix.opacity > 100 || style.paint.body.opacity > 100 {
                return Err("不透明度请输入 0 到 100 之间的整数。".into());
            }
            if style.font_family.as_ref().is_some_and(|name| {
                name.trim().is_empty() || name.encode_utf16().count() > 31 || name.contains('\0')
            }) {
                return Err("请输入有效的字体名称。".into());
            }
            if module == Module::Lyrics
                && style.music_note.as_deref().is_some_and(|value| {
                    !value.trim().is_empty() && parse_music_note(value).is_none()
                })
            {
                return Err("歌词音符请填单个字符（例如 ♪ ♫ ♩ ♬ 🎵），留空使用默认 ♪。".into());
            }
            if style.position.is_some_and(|position| {
                !(0.0..=1.0).contains(&position.x) || !(0.0..=1.0).contains(&position.y)
            }) {
                return Err("字幕位置超出预览画面。".into());
            }
            if style.size.is_some_and(|size| {
                !(0.0 < size.width && size.width <= 1.0 && 0.0 < size.height && size.height <= 1.0)
            }) {
                return Err("字幕区域宽高超出预览画面。".into());
            }
        }
        if !(MIN_POLICE_RECENT_LINES..=MAX_POLICE_RECENT_LINES)
            .contains(&self.subtitle_styles.recent_police_lines())
        {
            return Err(format!(
                "警频多条模式请输入 {MIN_POLICE_RECENT_LINES} 到 {MAX_POLICE_RECENT_LINES} 条。"
            )
            .into());
        }
        if !(MIN_NPC_MAX_LINES..=MAX_NPC_MAX_LINES).contains(&self.npc_max_lines) {
            return Err(format!(
                "NPC 字幕最多显示条数请选择 {MIN_NPC_MAX_LINES} 到 {MAX_NPC_MAX_LINES} 条。"
            )
            .into());
        }
        if self.npc_nearby_lines > MAX_NPC_NEARBY_LINES {
            return Err(format!("NPC 次行数量请选择 0 到 {MAX_NPC_NEARBY_LINES} 人。").into());
        }
        if !POLICE_IDLE_SECONDS_RANGE.contains(&self.subtitle_styles.police_idle_seconds()) {
            return Err("警情卡兼容保留值（旧翻页时长）请输入 10 到 90 秒。".into());
        }
        if !POLICE_CARD_WIDTH_RANGE.contains(&self.subtitle_styles.police_card_width()) {
            return Err(format!(
                "警情卡宽度请输入 {} 到 {}（1080p 基准像素）。",
                POLICE_CARD_WIDTH_RANGE.start(),
                POLICE_CARD_WIDTH_RANGE.end()
            )
            .into());
        }
        if let Some(name) = self
            .subtitle_styles
            .police_lifecycle
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if !lifecycle_override_name_ok(name) {
                return Err(
                    "警情寿命覆盖文件请填写配置目录下的 .json 文件名（例如 police_lifecycle.json）。"
                        .into(),
                );
            }
        }
        if !POLICE_CARD_SCALE_RANGE.contains(&self.subtitle_styles.police_card_scale()) {
            return Err(format!(
                "配置文件里的 police_card_scale（警情卡整卡百分比，旧字段）\
                 请输入 {} 到 {}。",
                POLICE_CARD_SCALE_RANGE.start(),
                POLICE_CARD_SCALE_RANGE.end()
            )
            .into());
        }
        if Channel::ALL.into_iter().any(|channel| {
            let offset = self.subtitle_styles.channel(channel).offset_ms;
            !(-MAX_SUBTITLE_OFFSET_MS..=MAX_SUBTITLE_OFFSET_MS).contains(&offset)
        }) {
            return Err("字幕时间微调请输入 -5000 到 5000 之间的整数。".into());
        }
        if !BOTTOM_MARGIN_RANGE.contains(&self.bottom_margin) {
            return Err("距画面底部请输入 2 到 45 之间的百分比。".into());
        }
        let hotkeys = [self.settings_hotkey, self.toggle_hotkey]
            .into_iter()
            .chain(self.channel_hotkeys())
            .flatten();
        let mut assigned = Vec::new();
        for key in hotkeys {
            if assigned.contains(&key) {
                return Err(format!("快捷键 {key} 已分配给另一项功能。").into());
            }
            assigned.push(key);
        }
        if self.resource_dir.as_os_str().is_empty() {
            return Err("请选择资源目录。".into());
        }
        if self
            .hud_layout_file
            .as_ref()
            .is_some_and(|value| value.as_os_str().is_empty())
        {
            return Err("界面布局文件路径为空。".into());
        }
        Ok(())
    }
}

/// Resolve resources as the plugin does, relative to the directory containing the DLL.
pub fn configured_resource_directory(directory: &Path) -> Result<PathBuf> {
    let settings = Settings::read(&directory.join("hearclear.json"))?;
    Ok(settings.resource_root(directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 位置预览的样式指纹不能带位置与尺寸：只挪位置不该让预览重排文字。
    #[test]
    fn 位置变了不影响样式指纹() {
        let mut settings = Settings::default();
        let before = settings.module_style_key(Module::Dialogue, None);
        let block = settings.subtitle_styles.blocks.get_mut(Module::Dialogue);
        block.position = Some(HudPosition { x: 0.2, y: 0.3 });
        block.size = Some(HudSize {
            width: 0.4,
            height: 0.2,
        });
        assert_eq!(before, settings.module_style_key(Module::Dialogue, None));
        // 字间距变了就是画面变了，指纹必须跟着变（字号走面板那条路）。
        settings
            .subtitle_styles
            .blocks
            .get_mut(Module::Dialogue)
            .letter_spacing = 2;
        assert_ne!(before, settings.module_style_key(Module::Dialogue, None));
        // 字体族变了也要跟着变。
        let mut custom = Settings::default();
        custom
            .subtitle_styles
            .blocks
            .get_mut(Module::Dialogue)
            .font_family = Some("自定义字体".into());
        assert_ne!(
            custom.module_style_key(Module::Dialogue, None),
            Settings::default().module_style_key(Module::Dialogue, None)
        );
        // 显示模式（单语 ↔ 双语）变了也要跟着变：双语会多一行原文副行。
        let mut bilingual = Settings::default();
        bilingual.display = Display::Bilingual;
        assert_ne!(
            bilingual.module_style_key(Module::Dialogue, None),
            Settings::default().module_style_key(Module::Dialogue, None)
        );
    }

    #[test]
    fn the_music_note_defaults_to_eighth_note_and_roundtrips() -> Result<()> {
        assert_eq!(DEFAULT_MUSIC_NOTE, '\u{266a}');
        assert_eq!(BlockStyles::default().lyrics.music_note(), '♪');
        assert_eq!(parse_music_note("♪"), Some('♪'));
        assert_eq!(parse_music_note(" ♫ "), Some('♫'));
        // 增补平面字符在 UTF-16 里占两格，仍算单个字符。
        assert_eq!(parse_music_note("🎵"), Some('🎵'));
        for bad in ["", "   ", "ab", "♪♪", "a b", "\n", "\u{0}"] {
            assert_eq!(parse_music_note(bad), None, "非法音符 {bad:?}");
        }
        let root = std::env::temp_dir().join(format!("gamesub-note-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(
            Settings::read(&file)?
                .subtitle_styles
                .blocks
                .lyrics
                .music_note(),
            '♪'
        );
        fs::write(
            &file,
            r#"{"subtitle_styles":{"blocks":{"lyrics":{"music_note":"♫"}}}}"#,
        )?;
        let read = Settings::read(&file)?;
        assert_eq!(read.subtitle_styles.blocks.lyrics.music_note(), '♫');
        assert_eq!(
            read.subtitle_styles.blocks.lyrics.music_note,
            Some("♫".into())
        );
        // 空串按留空处理，回退默认。
        fs::write(
            &file,
            r#"{"subtitle_styles":{"blocks":{"lyrics":{"music_note":""}}}}"#,
        )?;
        assert_eq!(
            Settings::read(&file)?
                .subtitle_styles
                .blocks
                .lyrics
                .music_note(),
            '♪'
        );
        // 多个字符/空白字符在读取与保存时都要报错。
        fs::write(
            &file,
            r#"{"subtitle_styles":{"blocks":{"lyrics":{"music_note":"♪♪"}}}}"#,
        )?;
        assert!(Settings::read(&file).is_err());
        let mut astral = Settings::default();
        astral.subtitle_styles.blocks.lyrics.music_note = Some("🎵".into());
        astral.save(&file)?;
        assert_eq!(
            Settings::read(&file)?
                .subtitle_styles
                .blocks
                .lyrics
                .music_note(),
            '🎵'
        );
        let mut invalid = Settings::default();
        invalid.subtitle_styles.blocks.lyrics.music_note = Some("ab".into());
        assert!(invalid.save(&file).is_err());
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    /// 字幕历史默认「清除」（保持原有行为），JSON 用 kebab-case 的
    /// `clear` / `keep`，旧配置缺字段时也读成默认清除。
    #[test]
    fn caption_history_defaults_to_clear_and_roundtrips() -> Result<()> {
        assert_eq!(
            SubtitleStyles::default().caption_history,
            CaptionHistory::Clear
        );
        assert!(!CaptionHistory::Clear.keeps_history());
        assert!(CaptionHistory::Keep.keeps_history());
        let json = serde_json::to_value(SubtitleStyles::default()).unwrap();
        assert_eq!(json["caption_history"], "clear");
        let keep: SubtitleStyles =
            serde_json::from_value(serde_json::json!({"caption_history": "keep"})).unwrap();
        assert_eq!(keep.caption_history, CaptionHistory::Keep);
        let legacy: SubtitleStyles = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(legacy.caption_history, CaptionHistory::Clear);
        assert!(serde_json::from_value::<SubtitleStyles>(
            serde_json::json!({"caption_history": "retain"})
        )
        .is_err());

        // 整份设置存盘再读回：保留模式不能丢，默认仍是清除。
        let root =
            std::env::temp_dir().join(format!("gamesub-caption-history-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.caption_history,
            CaptionHistory::Clear
        );
        let mut settings = Settings::default();
        settings.subtitle_styles.caption_history = CaptionHistory::Keep;
        settings.save(&file)?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.caption_history,
            CaptionHistory::Keep
        );
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn police_card_style_defaults_to_persistent_and_roundtrips_kebab_case() {
        assert_eq!(
            SubtitleStyles::default().police_card_style,
            PoliceCardStyle::Persistent
        );
        let json = serde_json::to_value(SubtitleStyles::default()).unwrap();
        assert_eq!(json["police_card_style"], "persistent");
        let upstream: SubtitleStyles =
            serde_json::from_value(serde_json::json!({"police_card_style": "upstream"})).unwrap();
        assert_eq!(upstream.police_card_style, PoliceCardStyle::Upstream);
        let legacy: SubtitleStyles = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(legacy.police_card_style, PoliceCardStyle::Persistent);
        assert!(serde_json::from_value::<SubtitleStyles>(
            serde_json::json!({"police_card_style": "other"})
        )
        .is_err());
    }

    /// 静态警频的「按角色着色」默认关闭（统一用设置里的标签颜色），可往返读写。
    #[test]
    fn police_role_colors_default_to_off_and_roundtrip() {
        assert!(!SubtitleStyles::default().police_role_colors());
        let json = serde_json::to_value(SubtitleStyles::default()).unwrap();
        assert!(json.get("police_role_colors").is_none());
        let legacy: SubtitleStyles = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!legacy.police_role_colors());
        let on: SubtitleStyles =
            serde_json::from_value(serde_json::json!({"police_role_colors": true})).unwrap();
        assert!(on.police_role_colors());
    }

    /// 上游 Veyra 警频的并发条数由上游字幕栈决定（主/副两条同时出现也不被
    /// 「单条」「多条最多保留」截断）；原版才读取这两个设置。
    #[test]
    fn upstream_feed_limit_ignores_original_feed_line_settings() {
        assert!(PoliceCardStyle::Persistent.uses_feed_line_settings());
        assert!(!PoliceCardStyle::Upstream.uses_feed_line_settings());
        let mut styles = SubtitleStyles::default();
        assert_eq!(styles.upstream_feed_limit(), 3);
        styles.police_feed = PoliceFeedMode::Latest;
        assert_eq!(styles.upstream_feed_limit(), 3);
        styles.police_feed = PoliceFeedMode::Recent;
        styles.police_recent_lines = Some(1);
        assert_eq!(styles.upstream_feed_limit(), 3);
        styles.police_recent_lines = Some(10);
        assert_eq!(styles.upstream_feed_limit(), 3);
    }

    /// 方案 V2 §8.3 的验收字节：调色板给的是 sRGB，画到 GDI 上必须是 BGRA。
    #[test]
    fn the_palette_turns_srgb_into_bgra_at_one_boundary() {
        assert_eq!(
            police_palette_rgb_to_bgra([0xFF, 0x8B, 0x85], 200),
            [0x85, 0x8B, 0xFF, 200]
        );
        assert_eq!(
            police_palette_rgb_to_bgra([0xE8, 0xB6, 0x6A], 90),
            [0x6A, 0xB6, 0xE8, 90]
        );
        assert_eq!(
            police_palette_rgb_to_bgra([0x12, 0x12, 0x14], 158),
            [0x14, 0x12, 0x12, 158]
        );
        assert_eq!(
            police_palette_rgb_to_bgra([0xA9, 0xC8, 0xDC], 255),
            [0xDC, 0xC8, 0xA9, 255]
        );
        // 没设自定义颜色时走调色板；设了就以用户颜色为准（同样交换 R/B）。
        let unset = InkStyle {
            color: None,
            opacity: 100,
        };
        assert_eq!(
            unset.police_ink([0xFF, 0x8B, 0x85], 255),
            [0x85, 0x8B, 0xFF, 255]
        );
        let custom = InkStyle {
            color: Some([0x10, 0x20, 0x30]),
            opacity: 100,
        };
        assert_eq!(
            custom.police_ink([0xFF, 0x8B, 0x85], 255),
            [0x30, 0x20, 0x10, 255]
        );
        // D19：没自定义颜色时透明度同样生效（以前这里永远是 255）。
        let faded = InkStyle {
            color: None,
            opacity: 60,
        };
        assert_eq!(
            faded.police_ink([0xFF, 0x8B, 0x85], 255),
            [0x85, 0x8B, 0xFF, 153]
        );
        assert_eq!(scale_opacity(100, 158), 158);
    }

    #[test]
    fn the_card_scale_defaults_to_one_hundred_and_stays_in_range() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-card-scale-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_scale(),
            100
        );
        fs::write(&file, r#"{"subtitle_styles":{"police_card_scale":140}}"#)?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_scale(),
            140
        );
        // 旧字段在设置界面里已经改不了：越界时夹回范围，不让整份设置读不出来。
        fs::write(&file, r#"{"subtitle_styles":{"police_card_scale":251}}"#)?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_scale(),
            *POLICE_CARD_SCALE_RANGE.end()
        );
        fs::write(&file, r#"{"subtitle_styles":{"police_card_scale":29}}"#)?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_scale(),
            *POLICE_CARD_SCALE_RANGE.start()
        );
        // 保存（以及界面写回）仍然严格拒绝越界值。
        let mut invalid = Settings::default();
        invalid.subtitle_styles.police_card_scale = Some(251);
        assert!(invalid.save(&file).is_err());
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn legacy_fields_outside_range_are_clamped_on_read_but_strict_on_save() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("gamesub-legacy-clamp-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(
            &file,
            r#"{"bottom_margin":2.0,"subtitle_styles":{"police_idle_seconds":200}}"#,
        )?;
        let high = Settings::read(&file)?;
        assert_eq!(high.subtitle_styles.police_idle_seconds(), 90);
        assert_eq!(high.bottom_margin, 0.45);
        fs::write(
            &file,
            r#"{"bottom_margin":0.0,"subtitle_styles":{"police_idle_seconds":1}}"#,
        )?;
        let low = Settings::read(&file)?;
        assert_eq!(low.subtitle_styles.police_idle_seconds(), 10);
        assert_eq!(low.bottom_margin, 0.02);
        // 旧配置里「多条最多保留」允许到 12，现在上限 10：读取时夹回，不挡启动。
        fs::write(&file, r#"{"subtitle_styles":{"police_recent_lines":12}}"#)?;
        let clamped = Settings::read(&file)?;
        assert_eq!(clamped.subtitle_styles.recent_police_lines(), 10);
        fs::write(&file, r#"{"subtitle_styles":{"police_recent_lines":0}}"#)?;
        let clamped_low = Settings::read(&file)?;
        assert_eq!(clamped_low.subtitle_styles.recent_police_lines(), 1);

        let mut invalid_idle = Settings::default();
        invalid_idle.subtitle_styles.police_idle_seconds = Some(200);
        assert!(invalid_idle.save(&file).is_err());
        let mut invalid_margin = Settings::default();
        invalid_margin.bottom_margin = 2.0;
        assert!(invalid_margin.save(&file).is_err());
        let mut invalid_lines = Settings::default();
        invalid_lines.subtitle_styles.police_recent_lines = Some(11);
        assert!(invalid_lines.save(&file).is_err());
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn the_lifecycle_override_only_accepts_a_plain_json_file_name() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-lifecycle-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_lifecycle(),
            None
        );
        fs::write(
            &file,
            r#"{"subtitle_styles":{"police_lifecycle":"police_lifecycle.json"}}"#,
        )?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_lifecycle(),
            Some("police_lifecycle.json")
        );
        // 越界的路径必须被拒绝，而不是悄悄去读配置目录之外的文件。
        for bad in [
            "../secrets.json",
            "sub/dir.json",
            "sub\\dir.json",
            "C:\\Windows\\win.json",
            ".hidden.json",
            "notes.txt",
        ] {
            fs::write(
                &file,
                format!(r#"{{"subtitle_styles":{{"police_lifecycle":"{bad}"}}}}"#),
            )?;
            assert!(
                Settings::read(&file).is_err(),
                "寿命覆盖文件名 {bad} 必须被拒绝"
            );
        }
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn the_police_card_width_defaults_to_360_and_stays_inside_its_range() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-width-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_width(),
            DEFAULT_POLICE_CARD_WIDTH
        );
        assert_eq!(DEFAULT_POLICE_CARD_WIDTH, 360);
        fs::write(&file, r#"{"subtitle_styles":{"police_card_width":380}}"#)?;
        assert_eq!(
            Settings::read(&file)?.subtitle_styles.police_card_width(),
            380
        );
        fs::write(&file, r#"{"subtitle_styles":{"police_card_width":200}}"#)?;
        assert!(Settings::read(&file).is_err(), "比 260 窄的卡宽必须被拒绝");
        fs::write(&file, r#"{"subtitle_styles":{"police_card_width":500}}"#)?;
        assert!(Settings::read(&file).is_err(), "比 420 宽的卡宽必须被拒绝");
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn autoshrink_is_off_unless_asked_for() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-fit-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        let settings = Settings::read(&file)?;
        for area in Module::ALL {
            assert!(
                !settings.subtitle_styles.blocks.get(area).fit_text(),
                "默认不该缩字：{area:?}"
            );
        }
        fs::write(
            &file,
            r#"{"subtitle_styles":{"blocks":{"npc":{"fit_text":true}}}}"#,
        )?;
        let settings = Settings::read(&file)?;
        assert!(settings.subtitle_styles.blocks.npc.fit_text());
        assert!(!settings.subtitle_styles.blocks.dialogue.fit_text());
        Ok(())
    }

    #[test]
    fn a_font_size_out_of_range_in_an_old_file_is_clamped() -> Result<()> {
        // 上下限收紧过（1000 → 80、13 → 8）：老配置里越界的字号要夹回范围，
        // 整份设置不能因此读不出来；只有界面保存时才严格报错。
        let root = std::env::temp_dir().join(format!("gamesub-big-font-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(
            &file,
            r#"{"text_size":200,"subtitle_styles":{"lyrics_size":180,"blocks":{"npc":{"text_size":220},"policeRadio":{"text_size":240,"secondary_text_size":180},"policeStatus":{"text_size":4,"heading_text_size":120,"secondary_text_size":90},"lyrics":{"text_size":190}}}}"#,
        )?;
        let settings = Settings::read(&file)?;
        let blocks = &settings.subtitle_styles.blocks;
        assert_eq!(settings.text_size, MAX_FONT_SIZE);
        assert_eq!(settings.subtitle_styles.lyrics_size, Some(MAX_FONT_SIZE));
        assert_eq!(blocks.npc.text_size, Some(MAX_FONT_SIZE));
        assert_eq!(blocks.police_radio.text_size, Some(MAX_FONT_SIZE));
        assert_eq!(blocks.police_radio.secondary_text_size, Some(MAX_FONT_SIZE));
        assert_eq!(blocks.police_status.text_size, Some(MIN_FONT_SIZE));
        assert_eq!(blocks.police_status.heading_text_size, Some(MAX_FONT_SIZE));
        assert_eq!(
            blocks.police_status.secondary_text_size,
            Some(MAX_FONT_SIZE)
        );
        assert_eq!(blocks.lyrics.text_size, Some(MAX_FONT_SIZE));
        // 保存仍然严格：界面上填错要看得见。
        let mut broken = Settings::default();
        broken.text_size = MAX_FONT_SIZE + 1;
        assert!(broken.save(&file).is_err(), "a typo still has to be caught");
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn npc_mode_accepts_both_names_and_rejects_a_typo() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-npc-mode-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, r#"{"npc_mode":"precision"}"#)?;
        assert_eq!(Settings::read(&file)?.npc_mode, NpcMode::Precision);
        fs::write(&file, r#"{"npc_mode":"completion"}"#)?;
        assert_eq!(Settings::read(&file)?.npc_mode, NpcMode::Completion);
        fs::write(&file, r#"{"npc_mode":"precise"}"#)?;
        assert!(
            Settings::read(&file).is_err(),
            "unknown mode must be rejected"
        );
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn npc_nearby_lines_defaults_to_three_and_clamps_old_configs() -> Result<()> {
        let root = std::env::temp_dir().join(format!("gamesub-nearby-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, "{}")?;
        assert_eq!(Settings::read(&file)?.npc_nearby_lines, 3);
        for value in 0..=MAX_NPC_NEARBY_LINES {
            fs::write(&file, format!(r#"{{"npc_nearby_lines":{value}}}"#))?;
            assert_eq!(Settings::read(&file)?.npc_nearby_lines, value);
        }
        fs::write(&file, r#"{"npc_nearby_lines":9}"#)?;
        assert_eq!(Settings::read(&file)?.npc_nearby_lines, MAX_NPC_NEARBY_LINES);
        let mut broken = Settings::default();
        broken.npc_nearby_lines = MAX_NPC_NEARBY_LINES + 1;
        assert!(broken.save(&file).is_err(), "saving an out-of-range value must fail");
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    /// V7-02：老配置里没有这个键时必须按默认关闭读出来；显式 true 要生效；
    /// 非布尔值必须被拒绝（deny_unknown_fields 风格，不静默吞掉写错的配置）。
    #[test]
    fn v7_02_npc_completion_startup_defaults_off_and_round_trips() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("gamesub-v7-02-startup-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("hearclear.json");
        fs::write(&file, r#"{"npc_mode":"completion"}"#)?;
        assert!(!Settings::read(&file)?.npc_completion_startup);
        fs::write(&file, r#"{"npc_completion_startup":true}"#)?;
        assert!(Settings::read(&file)?.npc_completion_startup);
        fs::write(&file, r#"{"npc_completion_startup":false}"#)?;
        assert!(!Settings::read(&file)?.npc_completion_startup);
        fs::write(&file, r#"{"npc_completion_startup":"yes"}"#)?;
        assert!(
            Settings::read(&file).is_err(),
            "a non-boolean switch value must be rejected"
        );

        // 存盘再读回来，开关不能丢。
        let mut settings = Settings::default();
        settings.npc_completion_startup = true;
        settings.save(&file)?;
        assert!(Settings::read(&file)?.npc_completion_startup);
        let _ = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn legacy_config_and_graphical_preferences_round_trip() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("gamesub-preferences-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| {
            let file = root.join("hearclear.json");
            fs::write(
                &file,
                r#"{"resource_dir":"字幕库","display":"source","bottom_margin":0.22}"#,
            )?;
            let before = Settings::read(&file)?;
            assert_eq!(before.subtitle_styles.blocks.dialogue.letter_spacing, 0);
            assert!(before.use_custom_layout && before.show_subtitles);
            assert!(before.media_stereo_filter);
            assert_eq!(before.npc_mode, NpcMode::Completion);
            assert_eq!(before.settings_hotkey, Some(OPEN_SETTINGS));
            assert_eq!(before.toggle_hotkey, Some(TOGGLE_SUBTITLES));
            assert_eq!(before.resource_root(&root), root.join("字幕库"));

            let mut after = Settings {
                show_subtitles: false,
                settings_hotkey: None,
                toggle_hotkey: Some("Alt+F23".parse()?),
                use_custom_layout: false,
                display: Display::Bilingual,
                ..before
            };
            after.subtitle_styles.blocks.dialogue.letter_spacing = 4;
            after.subtitle_styles.police_display = PoliceDisplay::CardOnly;
            after.subtitle_styles.police_recent_lines = Some(9);
            after.subtitle_styles.police_idle_seconds = Some(32);
            after
                .subtitle_styles
                .blocks
                .police_radio
                .secondary_text_size = Some(20);
            after
                .subtitle_styles
                .blocks
                .police_status
                .secondary_text_size = Some(17);
            assert!(after.subtitle_styles.police_display.shows_card());
            assert!(!after.subtitle_styles.police_display.shows_radio());
            after.save(&file)?;
            assert_eq!(Settings::read(&file)?, after);

            let invalid = Settings {
                text_size: 1200,
                ..after.clone()
            };
            assert!(invalid.save(&file).is_err());
            let duplicate = Settings {
                settings_hotkey: after.toggle_hotkey,
                ..after.clone()
            };
            assert!(duplicate.save(&file).is_err());
            assert_eq!(Settings::read(&file)?, after);

            let external = root.join("字幕库/ui");
            fs::create_dir_all(&external)?;
            let fallback = external.join("hud-layout.json");
            fs::write(&fallback, include_str!("../hud-layout.example.json"))?;
            assert_eq!(after.layout_path(&root)?, Some(fallback));
            assert!(after.load_hud_layout(&root)?.is_some());

            let local = root.join("hud-layout.json");
            fs::write(&local, include_str!("../hud-layout.example.json"))?;
            assert_eq!(after.layout_path(&root)?, Some(local));
            let missing = Settings {
                hud_layout_file: Some("missing.json".into()),
                ..after
            };
            assert!(missing.load_hud_layout(&root).is_err());
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(root);
        result.and_then(|()| cleanup.map_err(Into::into))
    }
}
