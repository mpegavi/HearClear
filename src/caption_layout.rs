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
}
