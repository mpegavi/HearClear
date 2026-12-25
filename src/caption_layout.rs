//! 经典字幕（电台 / 播客 / 路人）与上游 `GameSubCaption.qml` 对齐的纯逻辑。
//!
//! 这里只放无副作用、可在非 Windows 平台上单元测试的排版决策：原文/译文选择、
//! 单行与双行阈值、按行截断与省略、柔光阴影的 16 个采样点。真正的测量与绘制
//! 仍在 `plugin::overlay`（Windows 专属）。
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use crate::settings::Display;

/// 上游 `GameSubCaption.qml:117-118` 的 primary / secondary 选择。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// 主行（翻译优先，缺翻译或「原文」模式时回落到原文）。
    pub primary: String,
    /// 副行（仅双语模式且原文/译文都非空且不相等时显示原文）。
    pub secondary: String,
}

impl Selection {
    /// 上游 `captionVisible` 要求 `primary.trim().length > 0`。
    pub fn visible(&self) -> bool {
        !self.primary.trim().is_empty()
    }
}

/// 对应 `GameSubCaption.qml`：
/// `primary = displayMode === 1 ? original : translation.trim() ? translation : original`
/// `secondary = displayMode === 2 && translation.trim() && original.trim() && original !== translation ? original : ""`
pub fn select(display: Display, original: &str, translation: &str) -> Selection {
    let original = original.trim();
    let translation = translation.trim();
    let primary = match display {
        // 上游「原文」模式即使原文为空也取原文（随后由可见性检查整条隐藏），
        // 不会回落到译文。
        Display::Source => original,
        Display::Translation | Display::Bilingual => {
            if !translation.is_empty() {
                translation
            } else {
                original
            }
        }
    };
    let secondary = if display == Display::Bilingual
        && !translation.is_empty()
        && !original.is_empty()
        && original != translation
    {
        original
    } else {
        ""
    };
    Selection {
        primary: primary.to_owned(),
        secondary: secondary.to_owned(),
    }
}

/// 位置预览的「行数」口径与各模块的游戏上限。
///
/// 位置预览读数「可显示 N 行」里的 N 是**画面上实际画出的文字行数**：
/// 主文本折出来的行 + 看得见的原文副行（歌词不含标题与歌手）。同时 N 不得
/// 越过游戏自己的上限，否则预览会显示出游戏放不下的内容。
///
/// 各模块的上限来源：
///
/// | 模块 | 上限 | 常量出处 |
/// |---|---|---|
/// | 对白（电台/播客、NPC 对白） | 历史旧句 8 块 | `caption_timing::MAX_HISTORY` |
/// | 对白 | 单块主文本 2 行 | `primary_lines`（上游 `maximumLineCount`） |
/// | 对白 | 单块原文副行 1 行 | 上游 `originalLine: maximumLineCount: 1` |
/// | 歌词 | 滚动窗口可见 3 行（±2 槽位透明不画） | `plugin::lyrics_view` 的 -2..=+2 |
/// | 警频（原版外观） | 最多保留 10 条 | `settings::MAX_POLICE_RECENT_LINES` |
/// | 警频（上游外观） | 字幕栈 3 块 | `settings::MAX_UPSTREAM_CAPTION_LINES` |
/// | 警情卡 | 按内容条数排版，不按行 | —— |
pub mod preview_limits {
    use crate::settings::MAX_POLICE_RECENT_LINES;
    use crate::settings::MAX_UPSTREAM_CAPTION_LINES;

    /// 对白类：历史旧句的块数上限（游戏里 `StableCaption` 最多保留这么多句）。
    ///
    /// 等于 `caption_timing::MAX_HISTORY`；这里写成字面量是为了让这个上限
    /// 在非 Windows 构建里也能用，`上限与游戏常量一致` 那个测试盯着它。
    pub const DIALOGUE_HISTORY_BLOCKS: usize = 8;
    /// 对白类：单块主文本的行数上限（上游 `maximumLineCount: primaryLines`，最多 2 行）。
    pub const DIALOGUE_PRIMARY_LINES: i32 = 2;
    /// 对白类：单块原文副行的行数上限（上游 `originalLine: maximumLineCount: 1`）。
    pub const DIALOGUE_ORIGINAL_LINES: i32 = 1;
    /// 警频（原版外观）：最多保留的条数上限。
    pub const POLICE_RECENT_BLOCKS: u8 = MAX_POLICE_RECENT_LINES;
    /// 警频（上游外观）：字幕栈的块数上限。
    pub const UPSTREAM_STACK_BLOCKS: usize = MAX_UPSTREAM_CAPTION_LINES;
    /// 警频（上游外观）：一个字幕块里的文字行数上限（主行 + 原文副行）。
    pub const UPSTREAM_BLOCK_LINES: i32 = 2;

    /// 对白类：一块字幕最多能画出的文字行数（主文本 + 原文副行）。
    pub fn dialogue_block_lines(primary_lines: i32, has_original: bool) -> i32 {
        primary_lines.clamp(0, DIALOGUE_PRIMARY_LINES)
            + i32::from(has_original) * DIALOGUE_ORIGINAL_LINES
    }

    /// 对白类：整摞字幕（当前句 + 历史旧句）能画出的文字行数上限。
    ///
    /// 实际画出的行数还要受字幕带高度约束（放不下的旧句不画），
    /// 这个上限只是「最多也就这么多行」的硬边界。
    pub fn dialogue_stack_lines() -> i32 {
        (DIALOGUE_HISTORY_BLOCKS as i32 + 1) * dialogue_block_lines(DIALOGUE_PRIMARY_LINES, true)
    }

    /// 警频（上游外观）：整个字幕栈能画出的文字行数上限。
    pub fn upstream_stack_lines() -> i32 {
        UPSTREAM_STACK_BLOCKS as i32 * UPSTREAM_BLOCK_LINES
    }
}

/// 界面/字幕标签使用的语言（跟随字幕数据库语言）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabelLocale {
    ZhHans,
    ZhHant,
    Ko,
    Ru,
    En,
}

impl LabelLocale {
    pub fn from_language(language: &str) -> Self {
        let base = language.trim().to_ascii_lowercase();
        if base.starts_with("zh") {
            if base.contains("hant") || base.contains("-tw") || base.contains("-hk") || base.contains("-mo") {
                Self::ZhHant
            } else {
                Self::ZhHans
            }
        } else if base.starts_with("ko") {
            Self::Ko
        } else if base.starts_with("ru") {
            Self::Ru
        } else {
            Self::En
        }
    }
}

/// 经典字幕的前缀标签：上游 `prefix` 在 `npc` / `radio` / `podcast` 下分别给出
/// 「路人：」「电台：」「播客：」（简体中文用全角冒号）。
pub fn dialogue_label(npc: bool, podcast: bool) -> &'static str {
    if npc {
        "路人："
    } else if podcast {
        "播客："
    } else {
        "电台："
    }
}

fn dialogue_label_in(npc: bool, podcast: bool, locale: LabelLocale) -> &'static str {
    match locale {
        LabelLocale::ZhHans => dialogue_label(npc, podcast),
        LabelLocale::ZhHant => {
            if npc {
                "路人："
            } else if podcast {
                "播客："
            } else {
                "電台："
            }
        }
        LabelLocale::Ko => {
            if npc {
                "행인: "
            } else if podcast {
                "팟캐스트: "
            } else {
                "라디오: "
            }
        }
        LabelLocale::Ru => {
            if npc {
                "Прохожий: "
            } else if podcast {
                "Подкаст: "
            } else {
                "Радио: "
            }
        }
        LabelLocale::En => {
            if npc {
                "Pedestrian: "
            } else if podcast {
                "Podcast: "
            } else {
                "Radio: "
            }
        }
    }
}

/// 说话人编号转成上标数字（1–99）；0 或超出范围不加。
fn superscript_digits(number: u8) -> Option<String> {
    if number == 0 {
        return None;
    }
    let mut out = String::new();
    for digit in number.to_string().chars() {
        out.push(match digit {
            '0' => '\u{2070}',
            '1' => '\u{00b9}',
            '2' => '\u{00b2}',
            '3' => '\u{00b3}',
            '4' => '\u{2074}',
            '5' => '\u{2075}',
            '6' => '\u{2076}',
            '7' => '\u{2077}',
            '8' => '\u{2078}',
            '9' => '\u{2079}',
            _ => return None,
        });
    }
    Some(out)
}

/// 对话字幕的前缀标签：NPC 句带了说话人时直接用说话人的名字（「杰克：」），
/// 名字空着就退回频道通用标签（「路人：」）。名字太长会挤掉正文，最多留 16 个字。
/// 预测出来的补全句在冒号前加「（推测）」，和确认过的句子分开。
pub fn dialogue_prefix(
    npc: bool,
    podcast: bool,
    speaker: &str,
    predicted: bool,
    locale: LabelLocale,
    number: Option<u8>,
) -> String {
    let speaker = speaker.trim().trim_end_matches([':', '：']).trim();
    let default_label = dialogue_label_in(npc, podcast, locale);
    let mut body = if npc && !speaker.is_empty() {
        let mut name: String = speaker.chars().take(16).collect();
        if speaker.chars().count() > 16 {
            name.push('…');
        }
        name
    } else {
        default_label
            .trim()
            .trim_end_matches([':', '：'])
            .trim()
            .to_string()
    };
    // 没有说话人名字的路人（「路人：」）右上角加说话人编号：上标数字宽度一致，
    // 正文整列对齐；有名字的角色（「杰克：」）不加。
    if npc && speaker.is_empty() {
        if let Some(digits) = number.and_then(superscript_digits) {
            body.push_str(&digits);
        }
    }
    if predicted {
        body.push_str(match locale {
            LabelLocale::ZhHans => "（推测）",
            LabelLocale::ZhHant => "（推測）",
            LabelLocale::Ko => " (추정)",
            LabelLocale::Ru => " (прогноз)",
            LabelLocale::En => " (predicted)",
        });
    }
    let separator = if matches!(locale, LabelLocale::ZhHans | LabelLocale::ZhHant) {
        "："
    } else {
        ": "
    };
    format!("{body}{separator}")
}

/// 上游 `captionVisible`：字幕带至少能放下一个 12px 行（`band.height >= 6 + 12*lineRatio`）。
pub fn band_fits_one_line(band_height: i32, line_ratio: f32) -> bool {
    band_height as f32 >= 6.0 + 12.0 * line_ratio
}

/// 上游 `showSecondary`：`band.height >= 9 + 12*1.8*lineRatio`，且副行非空。
///
/// `line_ratio` 是上游 `FontMetrics.height / 100`（100px 行高 / 100）。
pub fn show_secondary(band_height: i32, has_secondary: bool, line_ratio: f32) -> bool {
    has_secondary && band_height as f32 >= show_secondary_threshold(line_ratio)
}

/// `showSecondary` 所需的字幕带高度阈值（上游 9 + 12×1.8×lineRatio）。
pub fn show_secondary_threshold(line_ratio: f32) -> f32 {
    9.0 + 12.0 * 1.8 * line_ratio
}

/// 上游 `primaryLines`：`band.height >= 6 + (showSecondary ? 3 : 0)
/// + (2 + (showSecondary ? 0.8 : 0)) * 12 * lineRatio` 时为 2 行，否则 1 行。
pub fn primary_lines(band_height: i32, show_secondary: bool, line_ratio: f32) -> i32 {
    if band_height as f32 >= primary_lines_threshold(show_secondary, line_ratio) {
        2
    } else {
        1
    }
}

/// `primaryLines` 取 2 行所需的字幕带高度阈值。
pub fn primary_lines_threshold(show_secondary: bool, line_ratio: f32) -> f32 {
    let secondary_extra = if show_secondary { 3.0 } else { 0.0 };
    let lines = 2.0 + if show_secondary { 0.8 } else { 0.0 };
    6.0 + secondary_extra + lines * 12.0 * line_ratio
}

/// 按**实际字号**算出的、字幕带放得下的主行数（至少 1 行）。
///
/// 上游 `primaryLines` 给的是「最多几行」，同时用 `fontPx` 把字号缩到刚好
/// 放得下（`GSC:160-168`）：`fit = (band.height - 6 - (showSecondary ? 3 : 0))
/// / ((primaryLines + (showSecondary ? .8 : 0)) * lineRatio)`。上游的字号跟着
/// 带走，所以「上限几行」就等于「放得下几行」。
///
/// 我们的字号不一定跟着缩：`fit_text` 关闭时字号就是用户设定的值（默认关闭），
/// 这时上游那条上限**不等于**带里放得下的行数——带里明明只够一行、却按两行
/// 排版，文字会溢出字幕带（面板被内容撑高，字幕压到别的模块上）。
/// 这里按实际字号再算一次：`floor((band.height - 6 - (showSecondary ? 3 : 0))
/// / (fontPx * lineRatio))`。
pub fn lines_that_fit(
    band_height: i32,
    font_size: i32,
    show_secondary: bool,
    line_ratio: f32,
) -> i32 {
    let vertical = band_height as f32 - 6.0 - if show_secondary { 3.0 } else { 0.0 };
    lines_in_available(vertical.floor() as i32, font_size, line_ratio)
}

/// 可用高度里放得下几行（行高 = 字号 × 行高比，至少 1 行）。
///
/// `lines_that_fit` 按上游「带高 - 6 - 副行 3」估算可用高度再套这个公式；
/// 调用方已经按自己的留白（`caption_edge`、`top_inset`）扣过可用高度时，
/// 直接用这个函数，不要再让上游那层常数扣一次。
pub fn lines_in_available(available: i32, font_size: i32, line_ratio: f32) -> i32 {
    let row = font_size.max(1) as f32 * line_ratio.max(0.01);
    ((available.max(0) as f32 / row).floor() as i32).max(1)
}

/// 主行数：上游的上限与「按实际字号放得下的行数」取小。
///
/// 上游 `maximumLineCount: primaryLines`（`GSC:238`）决定最多几行，
/// 超出部分 `ElideRight` 截断。我们额外受实际字号约束：带里放不下几行
/// 就只排几行，测量与绘制用同一个结果，不会一个按 1 行、另一个按 2 行画。
pub fn max_primary_lines(
    band_height: i32,
    show_secondary: bool,
    line_ratio: f32,
    font_size: i32,
) -> i32 {
    primary_lines(band_height, show_secondary, line_ratio).min(lines_that_fit(
        band_height,
        font_size,
        show_secondary,
        line_ratio,
    ))
}

/// 聊天式历史字幕的可见块数：从最下面开始（当前句在前、随后由近到远的旧句），
/// 块高加上 `gap` 间距累加不超过可用高度才显示，放不下的最旧行不画。
///
/// `heights` 按「当前句、最近旧句、更早旧句…」排列；`available_height` 是字幕带
/// 扣除上下留白后的内容高度（由调用方从 `band_height` 算出）；返回包含当前句在内的
/// 可见块数。当前句（第一块）即使单独超过可用高度也保留，避免整条字幕消失。
pub fn stacked_blocks_that_fit(heights: &[i32], gap: i32, available_height: i32) -> usize {
    let gap = gap.max(0);
    let mut used = 0i32;
    let mut count = 0usize;
    for &height in heights {
        let height = height.max(0);
        let cost = if count == 0 { height } else { gap + height };
        if count > 0 && used.saturating_add(cost) > available_height {
            break;
        }
        used = used.saturating_add(cost);
        count += 1;
    }
    count
}

/// 历史旧句的整体不透明度（约 70–80%）：当前句保持原亮度，旧句略暗区分新旧。
pub const HISTORY_OPACITY_PERCENT: u8 = 75;

/// 聊天式历史字幕的可见行数：与 `stacked_blocks_that_fit` 用同一套块选择规则，
/// 返回被选中的块实际折行后的总行数。
///
/// `blocks` 按「当前句、最近旧句、更早旧句…」排列，每项是（块高, 该块实际行数）。
/// 位置预览的「可显示 N 行」读数直接采用画面实际排出来的块与行数，不再单独按
/// 行高做容量估算，避免出现读数是容量、画面是块高的两套口径。
pub fn stacked_lines_that_fit(blocks: &[(i32, i32)], gap: i32, available_height: i32) -> i32 {
    let gap = gap.max(0);
    let mut used = 0i32;
    let mut lines = 0i32;
    let mut count = 0usize;
    for &(height, block_lines) in blocks {
        let height = height.max(0);
        let cost = if count == 0 { height } else { gap + height };
        if count > 0 && used.saturating_add(cost) > available_height {
            break;
        }
        used = used.saturating_add(cost);
        lines = lines.saturating_add(block_lines.max(0));
        count += 1;
    }
    lines
}

/// 字幕栈的可见块数：`current` 是当前句量出的高度（没有当前句或量不出时为 `None`），
/// `history` 是历史旧句高度（最近的在前）。
///
/// 当前句缺席（「保留」模式停顿后只剩历史）时规则与平时一致：从最近的一句开始按
/// 「块高 + `gap` ≤ 可用高度」累加，放不下的更旧行不画；最近的一块即使单独超过
/// 可用高度也保留，不会因为当前句不在就把历史整段藏掉。
pub fn dialogue_blocks_that_fit(
    current: Option<i32>,
    history: &[i32],
    gap: i32,
    available_height: i32,
) -> usize {
    let mut heights = Vec::with_capacity(history.len() + usize::from(current.is_some()));
    if let Some(height) = current.filter(|height| *height > 0) {
        heights.push(height);
    }
    heights.extend(history.iter().copied().filter(|height| *height > 0));
    stacked_blocks_that_fit(&heights, gap, available_height)
}

/// 历史旧句在 0..=255 下的整体 alpha（75% → 191）。
pub fn history_alpha() -> u8 {
    ((u16::from(HISTORY_OPACITY_PERCENT) * 255 + 50) / 100) as u8
}

/// 上游 `fontPx` 的 `fit` 部分（未提供自定义 placement 时）：
/// `fit = (band.height - 6 - (showSecondary ? 3 : 0)) / ((primaryLines + (showSecondary ? 0.8 : 0)) * lineRatio)`，
/// `fontPx = max(12, min(desired, fit))`。
///
/// 与上游唯一的偏差：当用户设定的 `desired` 本身小于 12 时不会再被抬高到 12，
/// 避免自动缩字反过来放大用户的字号。
pub fn fitted_font_size(
    desired: i32,
    band_height: i32,
    show_secondary: bool,
    primary_lines: i32,
    line_ratio: f32,
) -> i32 {
    let line_ratio = line_ratio.max(0.01);
    let vertical = band_height as f32 - 6.0 - if show_secondary { 3.0 } else { 0.0 };
    let lines = primary_lines as f32 + if show_secondary { 0.8 } else { 0.0 };
    let fit = (vertical / (lines * line_ratio)).floor() as i32;
    desired.min(fit.max(12))
}

/// 按行截断的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clamped {
    /// 实际要绘制的文本单元（超出时末尾带省略号）。
    pub units: Vec<u16>,
    /// 实际占用的行数。
    pub lines: usize,
    /// 是否发生了截断（即追加了省略号）。
    pub elided: bool,
}

const ELLIPSIS: u16 = 0x2026; // …

/// 把文本限制在 `max_lines` 行内：超出时在最后允许行末尾截断并追加省略号。
///
/// `line_ends[i]` 是第 `i` 行（从 0 起）结尾的 UTF-16 下标（不含换行符）；
/// `line_width(i)` 给出第 `i` 行的可用宽度；`fits(slice, width)` 判断一段
/// 单行文本是否放得下（由调用方用 `Surface::text_width` 度量）。
///
/// 对应上游 `Text.Wrap; maximumLineCount: N; elide: Text.ElideRight`。
pub fn clamp_to_lines(
    units: &[u16],
    line_ends: &[usize],
    max_lines: usize,
    line_width: impl Fn(usize) -> i32,
    mut fits: impl FnMut(&[u16], i32) -> bool,
    ellipsis: &[u16],
) -> Clamped {
    if units.is_empty() {
        return Clamped {
            units: Vec::new(),
            lines: 0,
            elided: false,
        };
    }
    let max_lines = max_lines.max(1);
    if line_ends.len() <= max_lines {
        return Clamped {
            units: units.to_vec(),
            lines: line_ends.len().max(1),
            elided: false,
        };
    }
    let mut cut = line_ends
        .get(max_lines - 1)
        .copied()
        .unwrap_or(units.len())
        .min(units.len());
    while cut > 0 && matches!(units[cut - 1], 9 | 10 | 13 | 32) {
        cut -= 1;
    }
    let mut line_start = if max_lines >= 2 {
        line_ends.get(max_lines - 2).copied().unwrap_or(0).min(cut)
    } else {
        0
    };
    while line_start < cut && matches!(units[line_start], 10 | 13) {
        line_start += 1;
    }
    let limit = line_width(max_lines - 1);
    // 去掉末尾的字符直到「最后一行 + 省略号」放得下；不拆代理对。
    while cut > line_start {
        let mut candidate = units[line_start..cut].to_vec();
        candidate.extend_from_slice(ellipsis);
        if fits(&candidate, limit) {
            break;
        }
        cut = pop_char(units, cut);
    }
    let mut result = units[..cut].to_vec();
    result.extend_from_slice(ellipsis);
    Clamped {
        units: result,
        lines: max_lines,
        elided: true,
    }
}

/// 去掉 `end` 前的最后一个 Unicode 标量（UTF-16 代理对一起删），返回新长度。
fn pop_char(units: &[u16], mut end: usize) -> usize {
    if end == 0 {
        return 0;
    }
    end -= 1;
    if (0xdc00..=0xdfff).contains(&units[end]) && end > 0 {
        if (0xd800..=0xdbff).contains(&units[end - 1]) {
            end -= 1;
        }
    }
    end
}

/// 上游 `GameSubCaption.qml:63-72` 的 `shadowTaps`，以及 `PoliceChannelOverlay.qml`
/// 的 `subtitleShadowTaps`：8 个角度 × 2 个半径 = 16 层黑色柔光。
///
/// 内环半径 1.5 @ 0.27 ×8；外环半径 3 @ 0.08 ×8（角度偏移 22.5°）。
/// NPC 在上游返回空数组（只有描边、没有柔光阴影）。
pub fn shadow_taps() -> Vec<(f32, f32, f32)> {
    let mut taps = Vec::with_capacity(16);
    for index in 0..8 {
        let angle = index as f32 * std::f32::consts::PI / 4.0;
        taps.push((1.5 * angle.cos(), 1.5 * angle.sin(), 0.27));
        let outer = angle + std::f32::consts::PI / 8.0;
        taps.push((3.0 * outer.cos(), 3.0 * outer.sin(), 0.08));
    }
    taps
}

/// 把 16 层柔光阴影换算成整数像素偏移与 0..=255 不透明度（与 `Surface::shadowed_text`
/// 的入参一致）。每层偏移按逐层四舍五入，与上游逐层副本各自取整一致。
pub fn shadow_taps_pixels() -> [(i32, i32, u8); 16] {
    let taps = shadow_taps();
    std::array::from_fn(|index| {
        let (dx, dy, alpha) = taps[index];
        (
            dx.round() as i32,
            dy.round() as i32,
            (alpha * 255.0).round() as u8,
        )
    })
}

/// 柔和阴影的颜色（上游 `#000000`）。
pub const SHADOW_INK: [u8; 3] = [0, 0, 0];

/// 省略号字符（UTF-16）。
pub fn ellipsis_units() -> [u16; 1] {
    [ELLIPSIS]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud_layout::Module;

    /// 位置预览的「上限」必须和游戏自己的常量一致：预览画出的行数／块数
    /// 不得越过游戏的上限。
    #[test]
    fn 预览行数上限与游戏常量一致() {
        use crate::settings::{MAX_POLICE_RECENT_LINES, MAX_UPSTREAM_CAPTION_LINES};
        // 旧句保留上限：字面量必须和游戏里 `StableCaption` 的一致。
        assert_eq!(
            preview_limits::DIALOGUE_HISTORY_BLOCKS,
            crate::caption_timing::MAX_HISTORY
        );
        // 上游字幕栈的块数上限（`visibleCaptionInputs.slice(0, 3)`）。
        assert_eq!(
            preview_limits::UPSTREAM_STACK_BLOCKS,
            MAX_UPSTREAM_CAPTION_LINES
        );
        // 警频「多条最多保留」的条数上限。
        assert_eq!(
            preview_limits::POLICE_RECENT_BLOCKS,
            MAX_POLICE_RECENT_LINES
        );
        // 单块主文本最多 2 行：上游 `primaryLines` 只会给 1 或 2 行。
        assert_eq!(
            preview_limits::DIALOGUE_PRIMARY_LINES,
            primary_lines(10_000, true, 0.3)
        );
        assert_eq!(
            preview_limits::DIALOGUE_PRIMARY_LINES,
            primary_lines(10_000, false, 0.3)
        );
        // 带再高也不会超过这个上限。
        assert!(max_primary_lines(10_000, true, 0.3, 27) <= preview_limits::DIALOGUE_PRIMARY_LINES);
        // 整摞字幕 = (历史块数 + 当前句) × (主文本 + 原文副行)。
        assert_eq!(preview_limits::dialogue_stack_lines(), 9 * 3);
        // 单块的行数：主文本按上限截断，原文副行算 1 行。
        assert_eq!(preview_limits::dialogue_block_lines(2, true), 3);
        assert_eq!(preview_limits::dialogue_block_lines(5, true), 3);
        assert_eq!(preview_limits::dialogue_block_lines(1, false), 1);
        // 上游字幕栈：3 块 × 每块最多 2 行。
        assert_eq!(preview_limits::upstream_stack_lines(), 6);
    }

    /// 聊天式历史字幕的行数：块选择与行数统计必须是同一套口径，
    /// 读到的行数就是画面上画出的行数。
    #[test]
    fn 历史字幕的行数与块选择同口径() {
        // 当前句 1 行 + 历史句按 2 行估：块选择与行数统计选出同一摞块。
        let blocks: Vec<(i32, i32)> = std::iter::once((38, 1))
            .chain(std::iter::repeat((76, 2)).take(8))
            .collect();
        let count = stacked_blocks_that_fit(
            &blocks.iter().map(|(height, _)| *height).collect::<Vec<_>>(),
            9,
            382,
        );
        assert_eq!(stacked_lines_that_fit(&blocks, 9, 382), 9);
        // 选中的块数不会超过历史块上限 + 当前句。
        assert!(count <= preview_limits::DIALOGUE_HISTORY_BLOCKS + 1);
    }

    #[test]
    fn prefix_inks_match_upstream() {
        // 上游 npc #F7E6A5 / 其余 #F38DBD（RGB），我们的默认色是 BGR。
        assert_eq!(Module::Npc.default_inks()[0], [165, 230, 247]);
        assert_eq!(Module::Dialogue.default_inks()[0], [189, 141, 243]);
        assert_eq!(dialogue_label(true, false), "路人：");
        assert_eq!(dialogue_label(false, true), "播客：");
        assert_eq!(dialogue_label(false, false), "电台：");
    }

    #[test]
    fn a_named_npc_speaker_replaces_the_generic_prefix() {
        assert_eq!(dialogue_prefix(true, false, "", false, LabelLocale::ZhHans, None), "路人：");
        // 说话人编号做成上标贴在「路人」右上角；有名字的人直接用名字，不加编号。
        assert_eq!(
            dialogue_prefix(true, false, "", false, LabelLocale::ZhHans, Some(1)),
            "路人\u{00b9}："
        );
        assert_eq!(
            dialogue_prefix(true, false, "", false, LabelLocale::En, Some(2)),
            "Pedestrian\u{00b2}: "
        );
        assert_eq!(
            dialogue_prefix(true, false, "杰克", false, LabelLocale::ZhHans, Some(1)),
            "杰克："
        );
        assert_eq!(
            dialogue_prefix(true, false, "", false, LabelLocale::ZhHans, Some(0)),
            "路人："
        );
        assert_eq!(
            dialogue_prefix(true, false, "", false, LabelLocale::ZhHans, Some(10)),
            "路人¹⁰："
        );
        assert_eq!(
            dialogue_prefix(false, false, "", false, LabelLocale::ZhHans, Some(1)),
            "电台："
        );
        assert_eq!(dialogue_prefix(true, false, "  ", false, LabelLocale::ZhHans, None), "路人：");
        assert_eq!(dialogue_prefix(true, false, " 杰克 ", false, LabelLocale::ZhHans, None), "杰克：");
        assert_eq!(dialogue_prefix(true, false, "播报员:", false, LabelLocale::ZhHans, None), "播报员：");
        // 编号只加在没名字的路人上；有名字的角色不加。
        assert_eq!(
            dialogue_prefix(true, false, "", false, LabelLocale::ZhHans, Some(1)),
            "路人¹："
        );
        assert_eq!(
            dialogue_prefix(true, false, "杰克", false, LabelLocale::ZhHans, Some(1)),
            "杰克："
        );
        // 电台和播客保持频道标签，不拿说话人字段顶替。
        assert_eq!(dialogue_prefix(false, true, "杰克", false, LabelLocale::ZhHans, None), "播客：");
        assert_eq!(dialogue_prefix(false, false, "杰克", false, LabelLocale::ZhHans, None), "电台：");
        let long = "很长的说话人名字很长的说话人名字很长的";
        let label = dialogue_prefix(true, false, long, false, LabelLocale::ZhHans, None);
        assert!(label.contains('…'), "{label}");
        assert_eq!(label.chars().count(), 18, "16 个字加省略号和冒号");
    }

    #[test]
    fn a_predicted_line_says_so_in_its_prefix() {
        assert_eq!(dialogue_prefix(true, false, "", true, LabelLocale::ZhHans, None), "路人（推测）：");
        assert_eq!(dialogue_prefix(true, false, "杰克", true, LabelLocale::ZhHans, None), "杰克（推测）：");
        // 预测句确认后再调用（predicted = false）就恢复普通前缀。
        assert_eq!(dialogue_prefix(true, false, "杰克", false, LabelLocale::ZhHans, None), "杰克：");
    }

    #[test]
    fn labels_follow_the_subtitle_language() {
        assert_eq!(dialogue_prefix(true, false, "", false, LabelLocale::Ko, None), "행인: ");
        assert_eq!(dialogue_prefix(false, true, "", false, LabelLocale::Ko, None), "팟캐스트: ");
        assert_eq!(dialogue_prefix(false, false, "", true, LabelLocale::En, None), "Radio (predicted): ");
        assert_eq!(dialogue_prefix(false, false, "", true, LabelLocale::Ru, None), "Радио (прогноз): ");
        assert_eq!(dialogue_prefix(true, false, "", true, LabelLocale::ZhHant, None), "路人（推測）：");
        assert_eq!(LabelLocale::from_language("ko"), LabelLocale::Ko);
        assert_eq!(LabelLocale::from_language("zh-Hant"), LabelLocale::ZhHant);
        assert_eq!(LabelLocale::from_language("ru"), LabelLocale::Ru);
    }

    #[test]
    fn display_mode_selection_follows_upstream() {
        // 0 译文：有译文用译文，否则原文。
        let picked = select(Display::Translation, "原句", "译句");
        assert_eq!(picked.primary, "译句");
        assert_eq!(picked.secondary, "");
        let picked = select(Display::Translation, "原句", "  ");
        assert_eq!(picked.primary, "原句");
        // 1 原文：只取原文，哪怕为空也不回落译文（由 visible 隐藏整条）。
        let picked = select(Display::Source, "  ", "译句");
        assert_eq!(picked.primary, "");
        assert!(!picked.visible());
        let picked = select(Display::Source, "原句", "译句");
        assert_eq!(picked.primary, "原句");
        // 2 双语：主行译句，副行原文；两者相同或任一为空时没有副行。
        let picked = select(Display::Bilingual, "原句", "译句");
        assert_eq!(picked.primary, "译句");
        assert_eq!(picked.secondary, "原句");
        assert_eq!(select(Display::Bilingual, "同句", "同句").secondary, "");
        assert_eq!(select(Display::Bilingual, "", "译句").secondary, "");
        assert_eq!(select(Display::Bilingual, "原句", "").primary, "原句");
        assert_eq!(select(Display::Bilingual, "原句", "").secondary, "");
    }

    #[test]
    fn a_band_shorter_than_one_twelve_px_line_hides_the_caption() {
        let ratio = 1.4;
        // 6 + 12*1.4 = 22.8
        assert!(!band_fits_one_line(22, ratio));
        assert!(band_fits_one_line(23, ratio));
    }

    #[test]
    fn line_counts_switch_at_upstream_thresholds() {
        let ratio = 1.4;
        // showSecondary: 9 + 12*1.8*1.4 = 39.24
        assert!(!show_secondary(39, true, ratio));
        assert!(show_secondary(40, true, ratio));
        assert!(!show_secondary(999, false, ratio));
        // primaryLines：双语 6+3+2.8*12*1.4 = 56.04；单语 6+2*12*1.4 = 39.6。
        assert_eq!(primary_lines(56, true, ratio), 1);
        assert_eq!(primary_lines(57, true, ratio), 2);
        assert_eq!(primary_lines(39, false, ratio), 1);
        assert_eq!(primary_lines(40, false, ratio), 2);
    }

    #[test]
    fn fitted_font_matches_upstream_clamps() {
        let ratio = 1.4;
        // 足够高时保持设定字号。
        assert_eq!(fitted_font_size(30, 150, true, 2, ratio), 30);
        // 高度不够时按 2 行 + 0.8 副行的公式缩小。
        // (80 - 9) / (2.8 * 1.4) = 18.1 -> 18
        assert_eq!(fitted_font_size(30, 80, true, 2, ratio), 18);
        // 单行：(60 - 6) / (2 * 1.4) = 19.2 -> 19
        assert_eq!(fitted_font_size(30, 60, false, 2, ratio), 19);
        // 下限 12，不放大超过设定字号。
        assert_eq!(fitted_font_size(30, 20, false, 2, ratio), 12);
        assert_eq!(fitted_font_size(8, 20, false, 2, ratio), 8);
    }

    #[test]
    fn clamp_to_lines_elides_the_overflowing_lines() {
        // 每个字符宽 1px，3 行文本共 30 个字符，每行 10 个。
        let units: Vec<u16> = (0..30)
            .map(|index| b'a' as u16 + (index % 26) as u16)
            .collect();
        let ends = [10usize, 20, 30];
        let fits = |slice: &[u16], width: i32| slice.len() as i32 <= width;

        let clamped = clamp_to_lines(&units, &ends, 2, |_| 10, fits, &[ELLIPSIS]);
        assert!(clamped.elided);
        assert_eq!(clamped.lines, 2);
        // 第二行末尾留一个位置给省略号：前 19 个字符 + '…'。
        assert_eq!(clamped.units.len(), 20);
        assert_eq!(*clamped.units.last().unwrap(), ELLIPSIS);

        // 单行模式同样只在最后允许行加省略号。
        let clamped = clamp_to_lines(&units, &ends, 1, |_| 10, fits, &[ELLIPSIS]);
        assert_eq!(clamped.lines, 1);
        assert_eq!(clamped.units.len(), 10);
        assert_eq!(*clamped.units.last().unwrap(), ELLIPSIS);

        // 放得下时原样返回、不标省略。
        let clamped = clamp_to_lines(&units, &ends, 3, |_| 10, fits, &[ELLIPSIS]);
        assert!(!clamped.elided);
        assert_eq!(clamped.units, units);
        assert_eq!(clamped.lines, 3);
    }

    #[test]
    fn clamp_respects_a_narrower_first_line_for_the_inline_prefix() {
        // 首行只有 6px（被前缀占掉 4px），后续行 10px。
        let units: Vec<u16> = std::iter::repeat_n(b'x' as u16, 25).collect();
        let ends = [6usize, 16, 25];
        let fits = |slice: &[u16], width: i32| slice.len() as i32 <= width;
        let clamped = clamp_to_lines(
            &units,
            &ends,
            2,
            |line| if line == 0 { 6 } else { 10 },
            fits,
            &[ELLIPSIS],
        );
        // 第二行：9 个字符 + '…'；总长 6 + 10 = 16。
        assert_eq!(clamped.lines, 2);
        assert_eq!(clamped.units.len(), 16);
        assert_eq!(*clamped.units.last().unwrap(), ELLIPSIS);
    }

    #[test]
    fn clamp_never_splits_a_surrogate_pair() {
        let mut units = vec![b'a' as u16; 9];
        units.push(0xd83d); // 😀 的高位代理
        units.push(0xde00);
        let ends = [units.len(), units.len()];
        let fits = |slice: &[u16], width: i32| slice.len() as i32 <= width;
        // 宽度 10 放不下 9 个 a + 代理对 + '…'（12 单元），必须整体删掉代理对。
        let clamped = clamp_to_lines(&units, &ends, 1, |_| 10, fits, &[ELLIPSIS]);
        assert_eq!(clamped.units.len(), 10);
        assert!(!clamped.units.contains(&0xd83d));
        assert!(!clamped.units.contains(&0xde00));
    }

    #[test]
    fn shadow_taps_match_upstream_two_rings() {
        assert_eq!(SHADOW_INK, [0, 0, 0]);
        assert_eq!(ellipsis_units(), [ELLIPSIS]);
        let taps = shadow_taps();
        assert_eq!(taps.len(), 16);
        assert_eq!(shadow_taps_pixels().len(), 16);
        let pixels = shadow_taps_pixels();
        let inner = pixels.iter().filter(|(_, _, alpha)| *alpha == 69).count();
        let outer = pixels.iter().filter(|(_, _, alpha)| *alpha == 20).count();
        assert_eq!(inner, 8);
        assert_eq!(outer, 8);
        // 半径 1.5 / 3 的整数偏移不会超过 3px。
        assert!(pixels
            .iter()
            .all(|&(dx, dy, _)| dx.abs() <= 3 && dy.abs() <= 3));
        assert!(pixels
            .iter()
            .any(|&(dx, dy, _)| dx.abs() == 3 || dy.abs() == 3));
    }

    /// 按实际字号算字幕带放得下几行。
    ///
    /// 上游的 `primaryLines` 是上限，字号跟着缩时上限就是放得下的行数；我们
    /// `fit_text` 关闭（默认）时字号就是用户设定值，上限不再等于放得下的行数。
    #[test]
    fn 按实际字号算放得下的行数() {
        let ratio = 1.4;
        // 双语、字号 27：行高 = 27 * 1.4 = 37.8。
        // 高度 81：(81 - 6 - 3) / 37.8 = 1.90 → 1 行。
        assert_eq!(lines_that_fit(81, 27, true, ratio), 1);
        // 高度 82：(82 - 6 - 3) / 37.8 = 1.93 → 1 行；83：(83-9)/37.8 = 1.96 → 1 行。
        assert_eq!(lines_that_fit(82, 27, true, ratio), 1);
        // 高度 130：(130 - 9) / 37.8 = 3.2 → 3 行。
        assert_eq!(lines_that_fit(130, 27, true, ratio), 3);
        // 单语（不扣副行的 3px）：(60 - 6) / 37.8 = 1.43 → 1 行。
        assert_eq!(lines_that_fit(60, 27, false, ratio), 1);
        // 缩过字号（fit_text 开启）后同样的带能放更多行。
        // 高度 130、字号 18：(130 - 9) / (18 * 1.4) = 4.80 → 4 行。
        assert_eq!(lines_that_fit(130, 18, true, ratio), 4);
        // 带里连一行都放不下时至少保留 1 行（由省略号收尾）。
        assert_eq!(lines_that_fit(23, 27, true, ratio), 1);
        assert_eq!(lines_that_fit(0, 27, true, ratio), 1);
        // 1 行→2 行的边界：双语 27px 字号需要带高 ≥ 2*37.8 + 9 = 84.6。
        // 84 → (84 - 9) / 37.8 = 1.98 → 1 行；85 → 2.01 → 2 行。
        assert_eq!(lines_that_fit(84, 27, true, ratio), 1);
        assert_eq!(lines_that_fit(85, 27, true, ratio), 2);
    }

    /// 位置预览的「可显示 N 行」读数：调用方按自己的留白扣过可用高度后直接算行数。
    #[test]
    fn 按可用高度直接算放得下的行数() {
        let ratio = 1.4;
        // 行高 27 × 1.4 = 37.8：可用 117 → floor(3.09) = 3 行。
        assert_eq!(lines_in_available(117, 27, ratio), 3);
        // 与 lines_that_fit 同一公式：带高扣掉上游的 6 + 副行 3 之后两边一致。
        assert_eq!(
            lines_that_fit(135, 27, true, ratio),
            lines_in_available(135 - 9, 27, ratio)
        );
        // 一行都放不下时至少保留 1 行。
        assert_eq!(lines_in_available(0, 27, ratio), 1);
    }

    /// 行数 = 上游上限与「按实际字号放得下的行数」取小。
    ///
    /// 这是「单行被排成多行」的回归防线：字幕带只够一行、字号又不缩时，
    /// 上游那条上限仍然是 2 行，按上限排版文字会溢出字幕带。
    #[test]
    fn 行数取上游上限与放得下行数的较小值() {
        let ratio = 1.4;
        // 上游上限：双语 56、双语带 81 → 上限 2 行；但 27px 字号只放得下 1 行。
        assert_eq!(primary_lines(81, true, ratio), 2);
        assert_eq!(max_primary_lines(81, true, ratio, 27), 1);
        // 默认字幕带 135、27px 字号：放得下 3 行，上限 2 行 → 仍是 2 行。
        assert_eq!(primary_lines(135, true, ratio), 2);
        assert_eq!(max_primary_lines(135, true, ratio, 27), 2);
        // 缩过字号后上限仍然生效（不会被放大成更多行）。
        assert_eq!(max_primary_lines(135, true, ratio, 18), 2);
        // 单语：带 60、字号 27 → 上限 2 行，实际只放得下 1 行。
        assert_eq!(primary_lines(60, false, ratio), 2);
        assert_eq!(max_primary_lines(60, false, ratio, 27), 1);
        // 带很矮时上游上限本来就是 1 行，两边一致。
        assert_eq!(max_primary_lines(39, false, ratio, 27), 1);
    }

    /// 宽度变化会改变折行数：同一段文本在宽字幕带里一行放得下，在窄带里折成
    /// 3 行；按行数截断后只画允许的行，并在最后一行补省略号。
    #[test]
    fn 宽度变化导致折行数变化() {
        // 20 个字符，每个 1px。
        let units: Vec<u16> = std::iter::repeat_n(b'x' as u16, 20).collect();
        let fits = |slice: &[u16], width: i32| slice.len() as i32 <= width;
        // 宽 20：一行放得下，不截断。
        let wide = clamp_to_lines(&units, &[20], 2, |_| 20, fits, &[ELLIPSIS]);
        assert!(!wide.elided);
        assert_eq!(wide.lines, 1);
        assert_eq!(wide.units, units);
        // 窄宽 8：折成 3 行（8/8/4），上限 2 行 → 截断并补省略号。
        let narrow = clamp_to_lines(&units, &[8, 16, 20], 2, |_| 8, fits, &[ELLIPSIS]);
        assert!(narrow.elided);
        assert_eq!(narrow.lines, 2);
        // 第二行 8px 里留 1 个位置给省略号：7 个 x + '…'，共 16 个单元。
        assert_eq!(narrow.units.len(), 16);
        assert_eq!(*narrow.units.last().unwrap(), ELLIPSIS);
    }

    /// 聊天式历史字幕：能显示几块由字幕带可用高度与块高 + 间距决定。
    #[test]
    fn 历史字幕按带高决定显示几块() {
        // 单行块高 38、间距 9、可用高度 117（默认带 135 扣上下各 9）：
        // 2 块 = 38+9+38 = 85 ≤ 117；3 块 = 132 > 117 → 只显示 2 块。
        assert_eq!(stacked_blocks_that_fit(&[38, 38, 38], 9, 117), 2);
        // 可用高度 132 才放得下 3 块。
        assert_eq!(stacked_blocks_that_fit(&[38, 38, 38], 9, 132), 3);
        // 单行带 50 扣留白后 32：只放得下当前句 1 块，历史一行不画。
        assert_eq!(stacked_blocks_that_fit(&[38, 38], 9, 32), 1);
        // 当前句带原文（70 高）：可用 117 放不下第二块（70+9+70 = 149）。
        assert_eq!(stacked_blocks_that_fit(&[70, 70], 9, 117), 1);
        // 可用高度 149 才能放下两块。
        assert_eq!(stacked_blocks_that_fit(&[70, 70], 9, 149), 2);
        // 当前句单独就超过可用高度也保留，后面的历史不再画。
        assert_eq!(stacked_blocks_that_fit(&[200, 38], 9, 117), 1);
        // 两行当前句（76 高）+ 单行历史（38）刚好 76+9+38 = 123 ≤ 140。
        assert_eq!(stacked_blocks_that_fit(&[76, 38], 9, 140), 2);
        // 没有块时返回 0。
        assert_eq!(stacked_blocks_that_fit(&[], 9, 117), 0);
    }

    /// 保留模式停顿后当前句为 None、只剩历史：历史照常按带高排，最近一句不会被藏掉。
    #[test]
    fn 当前句缺席时仍按带高显示历史旧句() {
        // 有当前句时与 stacked_blocks_that_fit 同口径。
        assert_eq!(dialogue_blocks_that_fit(Some(38), &[38, 38], 9, 117), 2);
        assert_eq!(dialogue_blocks_that_fit(Some(38), &[38, 38], 9, 32), 1);
        // 当前句量不出（高度 0）或不存在：只由历史旧句组成，最近一句仍显示。
        assert_eq!(dialogue_blocks_that_fit(Some(0), &[38, 38], 9, 32), 1);
        assert_eq!(dialogue_blocks_that_fit(None, &[38, 38], 9, 32), 1);
        // 带够高时历史两行都显示，更旧的一行仍受可用高度限制。
        assert_eq!(dialogue_blocks_that_fit(None, &[38, 38, 38], 9, 117), 2);
        assert_eq!(dialogue_blocks_that_fit(None, &[38, 38, 38], 9, 132), 3);
        // 历史也没有时返回 0（面板随后隐藏）。
        assert_eq!(dialogue_blocks_that_fit(None, &[], 9, 117), 0);
        // 高度 0 的历史块不占位置。
        assert_eq!(dialogue_blocks_that_fit(Some(38), &[0, 38], 9, 117), 2);
    }

    /// 聊天式历史字幕的可见行数：按块选择结果统计实际折行后的总行数。
    #[test]
    fn 历史字幕按实际块行数统计总数() {
        // 单行块高 38、间距 9、可用高度 117：选当前句 + 最近旧句共 2 块，总行数 2。
        assert_eq!(
            stacked_lines_that_fit(&[(38, 1), (38, 1), (38, 1)], 9, 117),
            2
        );
        // 当前句折成 2 行（76 高）+ 一条单行旧句（38 高）：76 + 9 + 38 = 123 > 117 → 只算当前句 2 行。
        assert_eq!(stacked_lines_that_fit(&[(76, 2), (38, 1)], 9, 117), 2);
        // 可用 123 时两块都放下：2 + 1 = 3 行。
        assert_eq!(stacked_lines_that_fit(&[(76, 2), (38, 1)], 9, 123), 3);
        // 与 dialogue_blocks_that_fit 的块选择完全一致：选中的块数相同，
        // 行数就是这些块的行数之和。
        let blocks = [(76, 2), (38, 1), (76, 2), (38, 1)];
        let gap = 9;
        let available = 250;
        let heights: Vec<i32> = blocks.iter().map(|&(height, _)| height).collect();
        let count = dialogue_blocks_that_fit(None, &heights, gap, available);
        let expected: i32 = blocks.iter().take(count).map(|&(_, lines)| lines).sum();
        assert_eq!(stacked_lines_that_fit(&blocks, gap, available), expected);
        // 当前句单独就超过可用高度也保留，行数照算；后面的旧句不再计入。
        assert_eq!(stacked_lines_that_fit(&[(200, 2), (38, 1)], 9, 117), 2);
        // 没有块时返回 0。
        assert_eq!(stacked_lines_that_fit(&[], 9, 117), 0);
    }

    /// 位置预览的矮框 1 行 / 高框多行：读数与预览都按块高 + 间距选出同样的块，
    /// 再统计这些块实际折行后的总行数。
    #[test]
    fn 矮框一行高框多行时读数与块行数一致() {
        // 预览缩略图尺度下的示例：单行块高 10、两行块高 20、间距 2。
        let gap = 2;
        // 矮框可用 12：当前句单行块（10）放得下，下一条历史（2+20）放不下 → 1 行。
        assert_eq!(
            stacked_lines_that_fit(&[(10, 1), (20, 2), (20, 2)], gap, 12),
            1
        );
        // 高框可用 76：当前句 10 + 3 条历史各 2 行（10+22+22+22 = 76）→ 7 行。
        assert_eq!(
            stacked_lines_that_fit(&[(10, 1), (20, 2), (20, 2), (20, 2)], gap, 76),
            7
        );
        // 再拉高到可用 98 时第 5 块（2+20）仍放不下（76+22 = 98 刚好放下 → 9 行）。
        assert_eq!(
            stacked_lines_that_fit(&[(10, 1), (20, 2), (20, 2), (20, 2), (20, 2)], gap, 98),
            9
        );
    }

    /// 样本块数量足够填满常见的大框：9 块（游戏上限 8 条历史 + 当前句）、
    /// 每块折成 2 行时，高框里画面行数由可用高度决定，不会被块数量提前卡住。
    #[test]
    fn 样本块足够填满常见高框() {
        let row = 38;
        let gap = 9;
        let blocks: Vec<(i32, i32)> = (0..9).map(|_| (row * 2, 2)).collect();
        // 400 高（去留白后可用 382）：4 块 2 行 = 8 行，4*76 + 3*9 = 331 ≤ 382；
        // 第 5 块再加 76 + 9 = 416 > 382 → 8 行，由框高决定而非样本数量。
        let lines = stacked_lines_that_fit(&blocks, gap, 382);
        assert_eq!(lines, 8);
        assert!(
            lines < 9 * 2,
            "must stop because of height, not sample count"
        );
        // 高框可用 756：9 块全部放下 = 18 行（9*76 + 8*9 = 756）。
        assert_eq!(stacked_lines_that_fit(&blocks, gap, 756), 18);
    }

    /// 历史旧句用更低的不透明度区分新旧（当前句保持 255）。
    #[test]
    fn 历史旧句比当前句更暗() {
        let alpha = history_alpha();
        assert_eq!(alpha, 191); // 75%
        assert!(alpha < 255);
        assert!(alpha >= 178); // 约 70%
        assert!(alpha <= 204); // 约 80%
    }

    /// 放不下时不缩字号：按带高与实际字号定行数上限，折行超出就截断加省略号。
    #[test]
    fn 放不下时保持字号按带高限行并截断省略() {
        let ratio = 1.4;
        let font = 27;
        // 双语单行带 81：上游上限 2 行，但 27px 字号只放得下 1 行。
        assert_eq!(primary_lines(81, true, ratio), 2);
        let max_lines = max_primary_lines(81, true, ratio, font);
        assert_eq!(max_lines, 1);
        // 20 个字符每字符 1px、宽 10px：折成 2 行，限制 1 行 → 截断并补 '…'。
        let units: Vec<u16> = std::iter::repeat_n(b'x' as u16, 20).collect();
        let fits = |slice: &[u16], width: i32| slice.len() as i32 <= width;
        let clamped = clamp_to_lines(
            &units,
            &[10, 20],
            max_lines as usize,
            |_| 10,
            fits,
            &[ELLIPSIS],
        );
        assert!(clamped.elided);
        assert_eq!(clamped.lines, 1);
        assert_eq!(clamped.units.len(), 10);
        assert_eq!(*clamped.units.last().unwrap(), ELLIPSIS);
        // 带够高时同样 27px 可以排 2 行（不因放不下而缩字号）。
        assert_eq!(max_primary_lines(135, true, ratio, font), 2);
    }
}
