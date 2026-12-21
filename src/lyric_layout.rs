//! 经典歌词视图的共享排版计算：可见行数、文本截断、逐字进度。
//!
//! 歌词视图的 GDI 与 GPU 两条渲染路径共用这里的公式：
//!
//! 1. 排版给出真实行数 `N` 与平均行高；
//! 2. 按面板可用高度算可见行数 `M = min(N, floor(可用高 / 行高))`；
//! 3. 文本按 `M` 行截断（切在行边界上，不会把半个字切掉）；
//! 4. 逐字进度按 `M` 摊算：第 `row` 行的点亮比例是
//!    `(progress × M - row × PROGRESS_SCALE)`，钳在 `0..=PROGRESS_SCALE`。
//!
//! 面板高度变化时只有 `M` 会变，进度不会跳；只有一行时这一行从头扫到尾。
//!
//! 进度刻度是 `0..=10000`（百分位的 100 倍）：切点因此能落在字符内部，
//! 高亮是连续扫过整行，而不是一个字符亮完再跳下一个。

use crate::settings::LyricsMode;

/// 逐字进度的刻度：`0..=10000` 表示 `0%..=100%`，比百分位细 100 倍。
///
/// 切点最终落在像素上，刻度只要比像素分辨率细就够；用整数刻度（而不是浮点）
/// 是为了让 GDI 与 GPU 两条渲染路径算出的切点完全一致。
pub const PROGRESS_SCALE: u16 = 10_000;

/// 可用高度能放下的行数（可以为 0）。
pub fn rows_that_fit(total_rows: i32, row_height: i32, available: i32) -> i32 {
    let total = total_rows.max(1);
    if row_height <= 0 {
        return total;
    }
    total.min((available.max(0) / row_height).max(0))
}

/// 主文本的可见行数：至少 1 行。
pub fn visible_rows(total_rows: i32, row_height: i32, available: i32) -> i32 {
    rows_that_fit(total_rows, row_height, available).max(1)
}

/// 整体进度落到第 `row` 行上的点亮比例（`0..=PROGRESS_SCALE`）。
///
/// `rows` 是可见行数 `M`，`row` 是可见行里的行号（从 0 开始）。
pub fn row_amount(progress: u16, rows: i32, row: i32) -> u16 {
    if rows <= 0 {
        return 0;
    }
    let scale = i32::from(PROGRESS_SCALE);
    (i32::from(progress) * rows - row * scale).clamp(0, scale) as u16
}

/// 第 `row` 行的逐字切点 x 坐标（已播与未播的分界）。
///
/// 已播区间是 `[left, cut)`、未播区间是 `[cut, right)`，两块互不重叠——
/// 切点上的字符只会被切点两侧各画一次（各占自己那半边），不会被整字重复绘制。
///
/// 切点按比例线性落在行内：进度刻度足够细时，切点能落在字符内部，
/// 高亮是连续扫过而不是一格一格跳。
pub fn row_cut(left: i32, right: i32, progress: u16, rows: i32, row: i32) -> i32 {
    let width = i64::from(right - left);
    let amount = i64::from(row_amount(progress, rows, row));
    left + (width * amount / i64::from(PROGRESS_SCALE)) as i32
}

/// 音符行：按可见字符数把整体进度拆成首段/次段两段。
///
/// 音符行分成「首行」和「后续行」两段分别绘制，两段的进度必须接得上：
/// 已唱字符数 = `percent × 可见总字符数 / PROGRESS_SCALE`，首段亮到该字符数，
/// 次段接着亮剩下的部分。`rest_chars` 只算**可见**的后续文字——面板只放得下
/// 一行时次段为空，整体进度全部落在首段上，这一行从头扫到尾。
///
/// 已唱字符数全程保留小数：先整除成「整字」再换算成百分比，会把切点量化到
/// 字符边界上（一个字符亮完才跳下一个）。这里把除法留到最后一步，
/// 首段/次段的比例因此是连续的，切点能落在字符内部。
pub fn split_progress(percent: u16, first_chars: usize, rest_chars: usize) -> (u16, u16) {
    let scale = u64::from(PROGRESS_SCALE);
    let first = first_chars.max(1) as u64;
    let rest = rest_chars as u64;
    let total = first + rest;
    // `covered` 的单位是「刻度 × 字符」：percent 先乘字符数，不先除刻度。
    let covered = u64::from(percent) * total;
    let head = (covered.min(first * scale) / first).min(scale) as u16;
    let tail = if rest == 0 {
        0
    } else {
        (covered.saturating_sub(first * scale) / rest).min(scale) as u16
    };
    (head, tail)
}

/// 按可见行数截断文本：切到第 `rows` 行的行尾。
///
/// `ends` 是每行结束处的 UTF-16 下标（由排版给出）；`rows` 为 0 时返回空文本。
pub fn truncate_rows(text: &[u16], ends: &[usize], rows: i32) -> Vec<u16> {
    if rows <= 0 {
        return Vec::new();
    }
    let cut = ends
        .get((rows - 1) as usize)
        .copied()
        .unwrap_or(text.len())
        .min(text.len());
    text[..cut].to_vec()
}

/// 按实测高度收行：先按平均行高估一个行数，再逐行减少到实测高度不超过可用高度。
///
/// 排版给出的行高是四舍五入后的平均值，实际量出来的一组行可能比“行数 × 平均行高”
/// 多几像素；如果直接用平均行高算出的行数去截断，整行高度会悄悄超过可用高度，
/// 被 `Rows` 的下边界夹到可见区上方，整句歌词反而一帧都画不出来。
///
/// `total_rows` 是排版给出的真实行数，`minimum` 是最少保留的行数（音符行的后续行
/// 可以为 0，普通行至少 1）。`measure(count)` 返回截断成 `count` 行后的实测高度。
pub fn fit_to_height(
    total_rows: i32,
    row_height: i32,
    available: i32,
    minimum: i32,
    mut measure: impl FnMut(i32) -> i32,
) -> i32 {
    let total = total_rows.max(1);
    let floor = minimum.clamp(0, total);
    let mut rows = rows_that_fit(total_rows, row_height, available)
        .max(floor)
        .min(total);
    while rows > floor && measure(rows) > available {
        rows -= 1;
    }
    rows
}

/// 当前行在可用区里的顶边：静止时垂直居中，并始终夹在可见区内。
///
/// 旧公式 `(center + motion).min((area_bottom - height).max(edge))` 在行高略超过
/// 可用高度时会算出小于 `area_top` 的顶边，随后 `LyricRow::draw` 因 `top < area_top`
/// 直接跳过整行——多行歌词被截断得刚好差一两像素时，整句就“跳掉不显示”。
/// 这里把顶边下限钉在 `area_top`：内容再高也从可见区顶端开始画，不会整行消失。
pub fn row_top(area_top: i32, area_bottom: i32, height: i32, motion: i32) -> i32 {
    let center = area_top + ((area_bottom - area_top - height) / 2).max(0);
    let limit = (area_bottom - height).max(area_top);
    (center + motion).clamp(area_top, limit.max(area_top))
}

/// 换句滚动的时长：与上游 `Behavior on scrollIndex` 的 380ms 一致。
pub const SCROLL_DURATION_MS: u64 = 380;

/// 换句滚动的缓动进度：0（起点）→ 1（落点），InOutCubic。
///
/// 上游用 `NumberAnimation { duration: 380; easing.type: Easing.InOutCubic }`
/// 驱动唯一的滚动标量；这里返回该标量从旧中心到新中心已经走过的比例。
pub fn scroll_progress(elapsed_seconds: f64, duration_seconds: f64) -> f64 {
    if duration_seconds <= 0.0 {
        return 1.0;
    }
    let t = (elapsed_seconds / duration_seconds).clamp(0.0, 1.0) as f32;
    f64::from(crate::ui_motion::ease_in_out_cubic(t))
}

/// 当前显示的中心行号（滚动标量）：从 `from` 滚到 `to`。
///
/// 单位是「行号」的实数；所有行共用这一个标量，位置只由它决定，
/// 因此换句时整列同步移动，不会各走各的。
pub fn scroll_position(from: f64, to: f64, progress: f64) -> f64 {
    from + (to - from) * progress.clamp(0.0, 1.0)
}

/// 行相对滚动中心的相位：0 = 中心，负 = 上方（已唱），正 = 下方（待唱）。
pub fn wheel_phase(row: f64, scroll: f64) -> f64 {
    row - scroll
}

/// 上游 `wheelPhase` 的透明度公式：
/// `(1 - min(1, |phase|) * (phase < 0 ? .74 : .44)) * clamp(0, 1, 2 - |phase|)`。
///
/// 中心行（相位 0）为 1；上一句（-1）为 0.26、下一句（+1）为 0.56；
/// 相位到 ±2 时为 0——新进入窗口的行从这里淡入，离开三行窗口的行在这里淡出。
pub fn wheel_opacity(phase: f64) -> f64 {
    let abs = phase.abs();
    let slope = if phase < 0.0 { 0.74 } else { 0.44 };
    let dim = 1.0 - abs.min(1.0) * slope;
    let window = (2.0 - abs).clamp(0.0, 1.0);
    (dim * window).clamp(0.0, 1.0)
}

/// 行透明度（0..=255），口径与 `wheel_opacity` 相同。
pub fn wheel_alpha(phase: f64) -> u8 {
    (wheel_opacity(phase) * 255.0).round() as u8
}

/// 统一行距（像素，中心到中心）：当前句与邻居句高度的平均再加行间距。
///
/// 与上游 `rowHeight = currentLyricHeight / 2 + neighborExtent / 2 + 16`
/// 同一个口径；换句时按 InOutCubic 从旧行距过渡到新行距。
pub fn row_step(current_height: i32, neighbor_height: i32, gap: i32) -> f64 {
    (f64::from(current_height) + f64::from(neighbor_height)) / 2.0 + f64::from(gap)
}

/// 行距过渡采样。
pub fn scroll_step(from_step: f64, to_step: f64, progress: f64) -> f64 {
    from_step + (to_step - from_step) * progress.clamp(0.0, 1.0)
}

/// 滚动采样：返回（中心行偏移，统一行距像素）。
///
/// 所有行的位移都从这个共享的 `base` 加上 `slot * step` 得到：
/// 相邻槽位间距恒为整像素 `step`，每帧每行的位移都等于 `base` 的变化量，
/// 做到真正的等距、同速。`scroll` 是上面那个连续滚动标量。
pub fn wheel_offsets(scroll: f64, row_step: f64) -> (i32, i32) {
    let step = row_step.round().max(1.0) as i32;
    let base = (-scroll * f64::from(step)).round() as i32;
    (base, step)
}

/// 槽位 `slot`（相对当前句：-2..=2）在滚轮上的中心偏移。
pub fn slot_offset(base: i32, step: i32, slot: i32) -> i32 {
    base + step * slot
}

/// 新布局的起始滚动标量：当前句在旧布局槽位 `old_slot` 时，让它第一帧维持原相位。
///
/// 旧布局里当前句槽位为 0、相位 = `0 - old_scroll`；新布局里它在 `old_slot`，
/// 要让第一帧相位不变：`old_slot - from = -old_scroll` ⇒ `from = old_scroll - old_slot`。
pub fn scroll_from_slot(old_slot: i32, old_scroll: f64) -> f64 {
    old_scroll - f64::from(old_slot)
}

/// 没有可对齐的旧行时整叠滑入的起始滚动标量：向后翻从下方（+1 相位）滚入。
pub fn scroll_from_direction(direction: i32) -> f64 {
    let direction = if direction < 0 { -1 } else { 1 };
    -f64::from(direction)
}

/// 多行（Scroll）面板高度被压到只够一行时，改用单行绘制路径。
///
/// 依据：单行模式的面板高度是 `max(font * 2, prefix_size * 6 / 5)`（默认
/// `prefix ≈ 5/3 font` 时就是 `2 * font`）；多行布局 compact 收缩的底线是
/// `font * 3`（`hud_layout.rs::compose_panels` 的 `base.font_size * minimum`，
/// `minimum = 3`）。高度不超过 `font * 3` 时没有多余行可滚，按单行画，
/// 字号固定为 `font`，不会在 compact 的 `body / 2` 临界点被压小再跳回。
pub fn single_line_fallback(height: i32, font: i32) -> bool {
    font > 0 && height > 0 && height <= font.saturating_mul(3)
}

/// 歌词面板的实际呈现模式：单行，还是多行（滚动）。
///
/// 「是否单行」只在这里判一次：设置里的单行模式，或多行面板被压到放不下
/// 第二行（`height <= font * 3`）时都按单行表现。
///
/// 换句状态机（`View::update`）与绘制（`View::draw`）用同一个结果，
/// 不会出现「按单行画、却还在跑多行滑动」的半帧错位。
pub fn effective_mode(setting: LyricsMode, height: i32, font: i32) -> LyricsMode {
    if setting == LyricsMode::SingleLine || single_line_fallback(height, font) {
        LyricsMode::SingleLine
    } else {
        setting
    }
}

/// 多行（Scroll）布局的 compact 判定：面板太矮或太窄时只画当前句。
///
/// 与多行排版（`Rows::new`）用同一套口径：高度不足 `font * 7`、或可用宽度
/// 不足 `font * 8` 时按 compact 排版——上一句/下一句都不画。
///
/// compact 时**没有可滚的行**：换句只剩「当前句整块上下滑一格再淡入」，
/// 看着像面板还很高、其实底下没有内容。`View::update` 用同一判定决定换句
/// 还要不要跑滑动，避免面板被拉矮后仍留下上下滑动的残影。
pub fn compact_layout(height: i32, wide: i32, font: i32) -> bool {
    font > 0 && (height < font.saturating_mul(7) || wide < font.saturating_mul(8))
}

/// 槽位内字形 ink 相对绘制盒左右边的内缩（像素）。
///
/// 布局盒是槽位的 advance 宽度（`widthIncludingTrailingWhitespace.ceil()`）；
/// 字形 ink 实际占据 `[left + inset.left, right - inset.right]`。由 DirectWrite
/// `GetOverhangMetrics` 得到：`overhang.left/right` 是字形越过布局盒边缘的距离
/// （负值表示缩进），所以左内缩 = `-overhang.left`、右内缩 = `-overhang.right`。
/// 拿不到度量时是 `(0, 0)`，排版退回原来的 advance 口径。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InkInset {
    pub left: i32,
    pub right: i32,
}

impl InkInset {
    /// 度量不可信（负值/把槽位吃光）时退回 `(0, 0)`，即原来的 advance 口径。
    pub fn sanitized(self, width: i32) -> Self {
        usable_inset(width, self)
    }

    /// 槽位里字形 ink 的宽度（像素，至少 1）。
    pub fn ink_width(self, width: i32) -> i32 {
        ink_width(width, usable_inset(width, self))
    }
}

/// 内缩是否可信：必须非负且给字形留下正的 ink 宽度，否则退回 advance 口径。
fn usable_inset(width: i32, inset: InkInset) -> InkInset {
    if width <= 0 || inset.left < 0 || inset.right < 0 || inset.left + inset.right >= width {
        InkInset::default()
    } else {
        inset
    }
}

/// 去掉左右内缩后的字形 ink 宽度（像素）。
fn ink_width(width: i32, inset: InkInset) -> i32 {
    if width <= 0 {
        0
    } else {
        (width - inset.left - inset.right).max(1)
    }
}

/// 一行里四块矩形的排布：前置槽位、首行文字、行尾槽位、后续行（不加 ink 修正）。
///
/// 居中时按「前置槽位 + 间距 + 首行文字 + 间距 + 行尾槽位」的总宽居中，
/// 行尾槽位（尾音符）紧贴首行文字末尾，间距与前置那一侧沿用同一个 `gap`。
/// 尾槽位是独立的矩形：尾音符单独画，不参与逐字变暗。
pub fn inline_rects(
    bounds: [i32; 4],
    lead_width: i32,
    text_width: i32,
    trail_width: i32,
    gap: i32,
    first_height: i32,
    centered: bool,
) -> [[i32; 4]; 4] {
    let zero = InkInset::default();
    inline_rects_ink(
        bounds,
        lead_width,
        zero,
        text_width,
        zero,
        trail_width,
        zero,
        gap,
        first_height,
        centered,
    )
}

/// 按字形 ink 边界排布四块矩形：两侧视觉空隙都等于 `gap`。
///
/// 槽位宽度本身（advance）不变，只调整各槽位的落点：前置音符的 ink 右缘到
/// 首行文字 ink 左缘、首行文字 ink 右缘到行尾音符 ink 左缘，都是恰好 `gap`。
/// 这样左右两侧都去掉了 advance 里的 side bearing，视觉空隙对称；总宽按
/// 「ink 宽 + gap」居中。字形仍然画在各自完整的 advance 槽位里，不会被裁切。
#[allow(clippy::too_many_arguments)]
pub fn inline_rects_ink(
    [left, top, right, bottom]: [i32; 4],
    lead_width: i32,
    lead_ink: InkInset,
    text_width: i32,
    text_ink: InkInset,
    trail_width: i32,
    trail_ink: InkInset,
    gap: i32,
    first_height: i32,
    centered: bool,
) -> [[i32; 4]; 4] {
    let lead_width = lead_width.max(0);
    let text_width = text_width.max(0);
    let trail_width = trail_width.max(0);
    let lead_ink = usable_inset(lead_width, lead_ink);
    let text_ink = usable_inset(text_width, text_ink);
    let trail_ink = usable_inset(trail_width, trail_ink);
    let lead_ink_width = ink_width(lead_width, lead_ink);
    let text_ink_width = ink_width(text_width, text_ink);
    let trail_ink_width = ink_width(trail_width, trail_ink);
    let trail_span = if trail_width > 0 {
        gap + trail_ink_width
    } else {
        0
    };
    let total = lead_ink_width + gap + text_ink_width + trail_span;
    let ink_left = if centered {
        left + ((right - left - total) / 2).max(0)
    } else {
        left
    };
    // 各槽位按「ink 边缘贴齐视觉间隙」反推绘制盒落点（盒宽仍是完整 advance）。
    let lead_left = ink_left - lead_ink.left;
    let lead_right = lead_left + lead_width;
    let text_left = ink_left + lead_ink_width + gap - text_ink.left;
    let text_right = text_left + text_width;
    let (trail_left, trail_right) = if trail_width > 0 {
        let trail_ink_left = text_right - text_ink.right + gap;
        let trail_left = trail_ink_left - trail_ink.left;
        (trail_left, trail_left + trail_width)
    } else {
        // 没有尾音符时尾槽位是空矩形（沿用旧口径：贴在文字末尾后一个 gap 处）。
        let empty = (text_right + gap).min(right);
        (empty, empty)
    };
    let split = (top + first_height).min(bottom);
    [
        [lead_left, top, lead_right, split],
        [text_left, top, text_right, split],
        [trail_left, top, trail_right, split],
        [left, split, right, bottom],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 只有一行时可见行数为一() {
        assert_eq!(visible_rows(1, 24, 480), 1);
    }

    #[test]
    fn 面板只够一行时截到一行() {
        // 真实 3 行、行高 24，面板只够 24 像素。
        assert_eq!(rows_that_fit(3, 24, 24), 1);
        assert_eq!(visible_rows(3, 24, 24), 1);
    }

    #[test]
    fn 面板够两行时截到两行() {
        assert_eq!(rows_that_fit(3, 24, 48), 2);
        assert_eq!(rows_that_fit(3, 24, 47), 1);
        assert_eq!(rows_that_fit(3, 24, 72), 3);
    }

    #[test]
    fn 面板变高变矮时可见行数连续变化() {
        let mut previous = rows_that_fit(3, 24, 0);
        for available in 0..=96 {
            let current = rows_that_fit(3, 24, available);
            assert!(current >= previous, "available={available}");
            assert!(current - previous <= 1, "available={available}");
            previous = current;
        }
        assert_eq!(previous, 3);
    }

    #[test]
    fn 逐字进度按可见行数摊算() {
        // 单行：整行从头扫到尾。
        assert_eq!(row_amount(0, 1, 0), 0);
        assert_eq!(row_amount(5000, 1, 0), 5000);
        assert_eq!(row_amount(PROGRESS_SCALE, 1, 0), PROGRESS_SCALE);
        // 三行：逐行点亮，每行占三分之一的进度。
        assert_eq!(row_amount(0, 3, 0), 0);
        assert_eq!(row_amount(3333, 3, 0), 9999);
        assert_eq!(row_amount(3333, 3, 1), 0);
        assert_eq!(row_amount(6666, 3, 1), 9998);
        assert_eq!(row_amount(6666, 3, 2), 0);
        assert_eq!(row_amount(PROGRESS_SCALE, 3, 2), PROGRESS_SCALE);
        // 已点亮的行不会回退。
        assert_eq!(row_amount(PROGRESS_SCALE, 3, 0), PROGRESS_SCALE);
        assert_eq!(row_amount(PROGRESS_SCALE, 3, 1), PROGRESS_SCALE);
    }

    #[test]
    fn 切点两侧的已播未播区间不重叠() {
        // 每一行的切点把该行切成 [left, cut) 与 [cut, right) 两段互不重叠的区间：
        // 切点上的字符不会被整字重复绘制。
        for left in [0, 17, 100] {
            for width in [1, 60, 240] {
                let right = left + width;
                for progress in 0..=PROGRESS_SCALE {
                    for rows in 1..=4i32 {
                        for row in 0..rows {
                            let cut = row_cut(left, right, progress, rows, row);
                            assert!((left..=right).contains(&cut));
                            let played = [left, cut];
                            let unplayed = [cut, right];
                            assert!(played[1] <= unplayed[0]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn 单行时切点覆盖整行() {
        assert_eq!(row_cut(10, 110, 0, 1, 0), 10);
        assert_eq!(row_cut(10, 110, 5000, 1, 0), 60);
        assert_eq!(row_cut(10, 110, PROGRESS_SCALE, 1, 0), 110);
    }

    /// 切点必须连续推进：相邻进度值的切点位移不超过 1 像素。
    ///
    /// 这是「逐字跳格」的回归防线——旧实现把已唱字符数整除成整字，
    /// 首段进度只能取 `100 / 首段字数` 的整数倍，10 个字的行只有 11 个取值，
    /// 切点每次整整跳一个字（300 像素的行上就是每次跳 30 像素）。
    #[test]
    fn 切点连续推进_单行不按整字跳格() {
        // 场景：多行歌词高度拉到只剩一行，首段 10 个字排满 300 像素（每字 30 像素）。
        let first = 10usize;
        let width = 300i32;
        let char_width = width / first as i32;
        let mut visited = std::collections::BTreeSet::new();
        let mut previous = row_cut(0, width, split_progress(0, first, 0).0, 1, 0);
        visited.insert(previous);
        for percent in 1..=PROGRESS_SCALE {
            let head = split_progress(percent, first, 0).0;
            let cut = row_cut(0, width, head, 1, 0);
            assert!(cut >= previous, "percent={percent} 切点回退了");
            assert!(
                cut - previous <= 1,
                "percent={percent} 切点一次跳了 {} 像素",
                cut - previous
            );
            assert!(
                cut - previous < char_width,
                "percent={percent} 切点跳了整字"
            );
            visited.insert(cut);
            previous = cut;
        }
        assert_eq!(previous, width);
        // 切点扫过整行的每一个像素（含字符内部），不是只停在字与字之间。
        assert_eq!(visited.len(), width as usize + 1);
    }

    /// 首段/次段两段都要连续推进，且两段的边界仍然接得上。
    #[test]
    fn 切点连续推进_首段与次段都连续() {
        let width = 300i32;
        let mut previous_head = row_cut(0, width, split_progress(0, 10, 10).0, 1, 0);
        let mut previous_tail = row_cut(0, width, split_progress(0, 10, 10).1, 1, 0);
        for percent in 1..=PROGRESS_SCALE {
            let (head, tail) = split_progress(percent, 10, 10);
            let head_cut = row_cut(0, width, head, 1, 0);
            let tail_cut = row_cut(0, width, tail, 1, 0);
            assert!(
                head_cut >= previous_head,
                "percent={percent} 首段切点回退了"
            );
            assert!(
                tail_cut >= previous_tail,
                "percent={percent} 次段切点回退了"
            );
            assert!(head_cut - previous_head <= 1, "percent={percent} 首段跳格");
            assert!(tail_cut - previous_tail <= 1, "percent={percent} 次段跳格");
            previous_head = head_cut;
            previous_tail = tail_cut;
        }
        assert_eq!(previous_head, width);
        assert_eq!(previous_tail, width);
        // 首段唱满的那一刻次段还没开始：两段按可见字符数接得上。
        let (head, tail) = split_progress(5000, 10, 10);
        assert_eq!(head, PROGRESS_SCALE);
        assert_eq!(tail, 0);
    }

    /// 只剩一行时（次段为空），首段进度就是整体进度本身，不能再按字符数取整。
    #[test]
    fn 进度拆分保留小数_单行与整体线性对应() {
        for percent in 0..=PROGRESS_SCALE {
            let (head, tail) = split_progress(percent, 10, 0);
            assert_eq!(head, percent, "percent={percent}");
            assert_eq!(tail, 0, "percent={percent}");
        }
    }

    #[test]
    fn 进度拆分按可见字符数计算() {
        // 首段 10 字、次段 10 字：50% 时首段刚好唱完。
        assert_eq!(split_progress(0, 10, 10), (0, 0));
        assert_eq!(split_progress(5000, 10, 10), (10000, 0));
        assert_eq!(split_progress(7500, 10, 10), (10000, 5000));
        assert_eq!(split_progress(PROGRESS_SCALE, 10, 10), (10000, 10000));
        // 次段没有可见字符时，整体进度全部落在首段。
        assert_eq!(split_progress(0, 10, 0), (0, 0));
        assert_eq!(split_progress(5000, 10, 0), (5000, 0));
        assert_eq!(split_progress(PROGRESS_SCALE, 10, 0), (10000, 0));
        // 首段比次段长时，首段先占满。
        assert_eq!(split_progress(2500, 20, 20), (5000, 0));
        assert_eq!(split_progress(5000, 20, 20), (10000, 0));
    }

    #[test]
    fn 截断切在行边界上() {
        let text: Vec<u16> = "abcdefghij".encode_utf16().collect();
        let ends = vec![4usize, 8, 10];
        assert_eq!(
            truncate_rows(&text, &ends, 1),
            "abcd".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(
            truncate_rows(&text, &ends, 2),
            "abcdefgh".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(truncate_rows(&text, &ends, 3), text);
        assert!(truncate_rows(&text, &ends, 0).is_empty());
    }

    #[test]
    fn 截断不会超过文本长度() {
        let text: Vec<u16> = "abc".encode_utf16().collect();
        let ends = vec![99usize];
        assert_eq!(truncate_rows(&text, &ends, 1), text);
    }

    #[test]
    fn 首行前后各有一个音符槽位() {
        let [lead, line, trail, _rest] = inline_rects([0, 0, 200, 40], 10, 60, 10, 5, 20, true);
        // 前置音符在文字左边，尾音符在文字右边，两者互不重叠。
        assert!(lead[2] <= line[0]);
        assert!(line[2] <= trail[0]);
        assert_eq!(lead[2] - lead[0], 10);
        assert_eq!(trail[2] - trail[0], 10);
        // 尾音符紧贴文字末尾，间距与前置那一侧一致。
        assert_eq!(trail[0] - line[2], 5);
        assert_eq!(line[0] - lead[2], 5);
    }

    #[test]
    fn 居中宽度含尾槽位() {
        let bounds = [0, 0, 200, 40];
        let with_trail = inline_rects(bounds, 10, 60, 10, 5, 20, true);
        let without_trail = inline_rects(bounds, 10, 60, 0, 5, 20, true);
        // 有尾音符时整行更宽，居中后起点更靠左。
        assert!(with_trail[0][0] < without_trail[0][0]);
        // 尾槽位的右边界正好是整行居中后的右边界。
        let total = 10 + 5 + 60 + 5 + 10;
        assert_eq!(with_trail[2][2], with_trail[0][0] + total);
        // 没有尾槽位时尾槽位是空矩形（不画任何东西）。
        assert_eq!(without_trail[2][0], without_trail[2][2]);
    }

    #[test]
    fn 左对齐时整行从左边界起() {
        let [lead, line, trail, rest] = inline_rects([30, 0, 200, 40], 10, 60, 10, 5, 20, false);
        assert_eq!(lead[0], 30);
        assert_eq!(line[0], 45);
        assert_eq!(trail[0], 110);
        // 后续行占满整块区域，从首行底部开始。
        assert_eq!(rest[0], 30);
        assert_eq!(rest[1], 20);
        assert_eq!(rest[2], 200);
    }

    /// 平均行高四舍五入后，实测高度可能比“行数 × 平均行高”多出几像素：
    /// 旧的 `rows_that_fit` 会多留一行，整行高度超过可用高度；`fit_to_height`
    /// 必须按实测高度再收一行。
    #[test]
    fn 实测高度超过可用高度时少显示一行() {
        // 平均行高 30、可用 60：rows_that_fit 给出 2 行；实际每行 30.4，2 行实测 61。
        assert_eq!(rows_that_fit(5, 30, 60), 2);
        let measured = |rows: i32| {
            if rows == 0 {
                0
            } else {
                (f64::from(rows) * 30.4).ceil() as i32
            }
        };
        assert_eq!(measured(2), 61);
        assert_eq!(fit_to_height(5, 30, 60, 0, measured), 1);
        assert!(measured(1) <= 60);

        // 音符行：后续行最少可以收成 0 行（只剩带音符的首行）。
        assert_eq!(fit_to_height(5, 30, 20, 0, measured), 0);
        // 普通行最少保留 1 行，即使一行也放不下，后面由 row_top 钉在可见区内。
        assert_eq!(fit_to_height(5, 30, -10, 1, measured), 1);
        // 实测不超限时与 rows_that_fit 一致。
        assert_eq!(fit_to_height(5, 30, 60, 0, |rows| rows * 30), 2);
    }

    /// 复现“多行歌词整句跳掉”：旧公式在行高略大于可用高度时算出 top < area_top，
    /// `LyricRow::draw` 的 `top < area[1]` 守卫会直接跳过整行（上一句/下一句也一起
    /// 被挤出画布）。`row_top` 把顶边夹回可见区，至少从可见区顶端画出来。
    #[test]
    fn 行高略超可用高度时整行不会被夹出可见区() {
        let (area_top, area_bottom) = (54, 162); // 可用高度 108，顶边带标题区
        let edge = 9;
        let height = 110; // 比可用高度多 2 像素
        let center = area_top + ((area_bottom - area_top - height) / 2).max(0);
        let old_last_top = (area_bottom - height).max(edge);
        let old_top = (center + 0).min(old_last_top);
        assert!(
            old_top < area_top,
            "旧公式把顶边算到 {old_top} < {area_top}，整行会被 draw 跳过"
        );
        assert_eq!(row_top(area_top, area_bottom, height, 0), area_top);

        // 行高正常时仍垂直居中。
        assert_eq!(row_top(50, 250, 100, 0), 100);
        // 滑入位移很大时也不越过可见区下限/上限。
        assert_eq!(row_top(50, 250, 100, 300), 150);
        assert!(row_top(50, 250, 140, 300) >= 50);
        assert!(row_top(50, 250, 100, -40) >= 50);
    }

    /// 尾音符前的视觉空隙必须与首音符前一致：两侧都按字形 ink 边缘对齐 `gap`。
    ///
    /// 构造用户遇到的不对称：音符槽位 advance 里 ink 偏右（左内缩大、右内缩小），
    /// 旧 advance 口径下文字→尾音符的视觉空隙会比首音符→文字大；ink 口径下两者相等。
    #[test]
    fn 音符两侧视觉空隙按字形ink对齐() {
        // 音符槽位 12，字形 ink 占 [4, 10]（左内缩 4、右内缩 2）；
        // 文字槽位 60，字形 ink 占 [1, 52]（左内缩 1、右内缩 8）。
        let lead_ink = InkInset { left: 4, right: 2 };
        let text_ink = InkInset { left: 1, right: 8 };
        let gap = 9;
        let bounds = [0, 0, 300, 40];
        let [lead, line, trail, _] = inline_rects_ink(
            bounds, 12, lead_ink, 60, text_ink, 12, lead_ink, gap, 20, true,
        );
        let lead_ink_right = lead[2] - lead_ink.right;
        let text_ink_left = line[0] + text_ink.left;
        let text_ink_right = line[2] - text_ink.right;
        let trail_ink_left = trail[0] + lead_ink.left;
        assert_eq!(text_ink_left - lead_ink_right, gap);
        assert_eq!(trail_ink_left - text_ink_right, gap);
        // 对照旧口径：两侧视觉空隙 = gap + 各自 bearing，尾侧更大（用户看到的现象）。
        let old = inline_rects(bounds, 12, 60, 12, gap, 20, true);
        let old_lead_gap = old[1][0] - old[0][2];
        let old_trail_gap = old[2][0] - old[1][2];
        assert_eq!(old_lead_gap, gap);
        assert_eq!(old_trail_gap, gap);
        // 旧口径实际视觉空隙还要加上 bearing。
        assert_eq!(old_trail_gap + text_ink.right + lead_ink.left, gap + 12);
        assert_eq!(old_lead_gap + lead_ink.right + text_ink.left, gap + 3);
        // 槽位宽度（advance）本身不变，只是落点变了，绘制盒不会裁到字形。
        assert_eq!(lead[2] - lead[0], 12);
        assert_eq!(line[2] - line[0], 60);
        assert_eq!(trail[2] - trail[0], 12);
        // 居中按 ink 总宽算：(12-4-2) + gap + (60-1-8) + gap + (12-4-2) = 6+9+51+9+6 = 81。
        let total = 6 + gap + 51 + gap + 6;
        let ink_left = (300 - total) / 2;
        assert_eq!(lead_ink_right, ink_left + 6);
        assert_eq!(trail_ink_left + 6, ink_left + total);
    }

    /// 没有尾槽位时与旧口径一致，且给 0 宽槽位传内缩不会算出负宽度。
    #[test]
    fn 无尾槽位和异常内缩退回advance口径() {
        let bounds = [0, 0, 200, 40];
        let zero = InkInset::default();
        let plain = inline_rects(bounds, 10, 60, 0, 5, 20, true);
        let inked = inline_rects_ink(bounds, 10, zero, 60, zero, 0, zero, 5, 20, true);
        assert_eq!(plain, inked);
        assert_eq!(inked[2][0], inked[2][2]);
        // 内缩把槽位吃光（left + right >= width）视为度量异常：退回 advance 口径，不变 0。
        let broken = InkInset {
            left: 20,
            right: 20,
        };
        let fallback = inline_rects_ink(bounds, 10, broken, 60, zero, 10, broken, 5, 20, true);
        let old = inline_rects(bounds, 10, 60, 10, 5, 20, true);
        assert_eq!(fallback, old);
        // 负内缩（度量越界）同样退回。
        let negative = InkInset { left: -2, right: 4 };
        let fallback = inline_rects_ink(bounds, 10, negative, 60, zero, 10, negative, 5, 20, true);
        assert_eq!(fallback, old);
        // 左对齐时 ink 左缘贴在 left 上。
        let [lead, _, _, _] = inline_rects_ink(
            [30, 0, 200, 40],
            10,
            InkInset { left: 3, right: 2 },
            60,
            zero,
            0,
            zero,
            5,
            20,
            false,
        );
        assert_eq!(lead[0] + 3, 30);
    }

    /// 换句滚动曲线：380ms InOutCubic，0→1，端点精确，中段对称。
    #[test]
    fn 滚动进度按缓动曲线在380毫秒走完() {
        let duration = SCROLL_DURATION_MS as f64 / 1000.0;
        assert_eq!(scroll_progress(0.0, duration), 0.0);
        assert_eq!(scroll_progress(duration, duration), 1.0);
        assert_eq!(scroll_progress(0.5, duration), 1.0);
        // 中点是 0.5；0.25 处为 4*0.25^3 = 0.0625（起步缓），0.75 处为 0.9375。
        let middle = scroll_progress(0.190, duration);
        assert!((middle - 0.5).abs() < 1e-6, "middle={middle}");
        let quarter = scroll_progress(0.095, duration);
        assert!((quarter - 0.0625).abs() < 1e-4, "quarter={quarter}");
        let three = scroll_progress(0.285, duration);
        assert!((three - 0.9375).abs() < 1e-4, "three={three}");
        // 时长为 0 时直接落到终点，不会卡在起点。
        assert_eq!(scroll_progress(0.0, 0.0), 1.0);
        // 单调不减。
        let mut last = 0.0;
        for step in 0..=100 {
            let value = scroll_progress(f64::from(step) / 100.0 * duration, duration);
            assert!(value >= last - 1e-9, "step={step}");
            assert!((0.0..=1.0).contains(&value));
            last = value;
        }
    }

    /// 一列行共享同一个滚动标量：换句过程中任意时刻都等距同速平移。
    #[test]
    fn 三行共享滚动标量_任意采样等距同速() {
        let step = 90.0;
        // 往后翻：中心行号从 -1（旧中心在坐标 -1）滚到 0，四个槽位 -2..=1 都可见。
        let duration = SCROLL_DURATION_MS as f64 / 1000.0;
        let mut start_positions: Option<[i32; 4]> = None;
        for sample in 0..=20 {
            let elapsed = duration * f64::from(sample) / 20.0;
            let progress = scroll_progress(elapsed, duration);
            let scroll = scroll_position(-1.0, 0.0, progress);
            let (base, step_px) = wheel_offsets(scroll, step);
            let offsets: [i32; 4] =
                std::array::from_fn(|i| slot_offset(base, step_px, i as i32 - 2));
            // 静止间距恒等于统一行距（等距）。
            for pair in offsets.windows(2) {
                assert_eq!(pair[1] - pair[0], 90, "sample={sample} offsets={offsets:?}");
            }
            // 每一行相对起点的位移完全相同（同速）：offsets[i] - start[i] 处处相等。
            match start_positions {
                None => start_positions = Some(offsets),
                Some(start) => {
                    let shift = offsets[0] - start[0];
                    for i in 0..4 {
                        assert_eq!(
                            offsets[i] - start[i],
                            shift,
                            "sample={sample} i={i} offsets={offsets:?}"
                        );
                    }
                }
            }
            if sample == 0 {
                // 起点：旧中心（槽位 -1）在 0 处，新中心（槽位 0）在 +1 行下方。
                assert_eq!(offsets[1], 0);
                assert_eq!(offsets[2], 90);
                assert_eq!(offsets[3], 180);
            }
            if sample == 20 {
                // 落点：新中心回到 0，上一句在 -1 行。
                assert_eq!(offsets[2], 0);
                assert_eq!(offsets[1], -90);
            }
        }
        // 中点时中心行号 -0.5：槽位 -1 与 0 的偏移正好是半行（±45）。
        let mid = scroll_position(-1.0, 0.0, scroll_progress(duration / 2.0, duration));
        let (base, step_px) = wheel_offsets(mid, step);
        assert_eq!(base, 45);
        assert_eq!(
            slot_offset(base, step_px, 0) - slot_offset(base, step_px, -1),
            90
        );
    }

    /// 相位边界的透明度：0 满亮、±1 与上游一致的 0.56 / 0.26、±2 完全不可见。
    #[test]
    fn 相位边界透明度与上游公式一致() {
        assert!((wheel_opacity(0.0) - 1.0).abs() < 1e-9);
        assert!((wheel_opacity(1.0) - 0.56).abs() < 1e-9);
        assert!((wheel_opacity(-1.0) - 0.26).abs() < 1e-9);
        assert!((wheel_opacity(0.5) - 0.78).abs() < 1e-9);
        assert!((wheel_opacity(-0.5) - 0.63).abs() < 1e-9);
        assert_eq!(wheel_opacity(2.0), 0.0);
        assert_eq!(wheel_opacity(-2.0), 0.0);
        assert_eq!(wheel_opacity(2.5), 0.0);
        assert_eq!(wheel_opacity(-9.0), 0.0);
        assert_eq!(wheel_alpha(0.0), 255);
        assert_eq!(wheel_alpha(1.0), 143);
        assert_eq!(wheel_alpha(-1.0), 66);
        assert_eq!(wheel_alpha(2.0), 0);
        assert_eq!(wheel_alpha(-2.0), 0);
    }

    /// 进入/离开窗口的行按相位淡入淡出：|phase| 从 1 到 2 单调降到 0，反向单调升。
    #[test]
    fn 进入与离开窗口的行透明度单调变化() {
        let mut leave = 255u8;
        for i in 0..=20 {
            let phase = 1.0 + f64::from(i) / 20.0;
            let alpha = wheel_alpha(phase);
            assert!(alpha <= leave, "phase={phase} alpha={alpha}");
            leave = alpha;
        }
        assert_eq!(leave, 0);

        let mut enter = 0u8;
        for i in (0..=20).rev() {
            let phase = 1.0 + f64::from(i) / 20.0;
            let alpha = wheel_alpha(phase);
            assert!(alpha >= enter, "phase={phase} alpha={alpha}");
            enter = alpha;
        }
        assert_eq!(enter, 143);

        // 上方离开/进入分支同样连续到 0。
        assert!(wheel_alpha(-1.2) < wheel_alpha(-1.0));
        assert!(wheel_alpha(-1.8) < wheel_alpha(-1.2));
        assert_eq!(wheel_alpha(-2.0), 0);
        // 移出相位窗口后是 0，不会反向变亮。
        assert_eq!(wheel_alpha(3.0), 0);
        assert_eq!(wheel_alpha(-3.0), 0);
    }

    /// 行距过渡：当前句/邻居句高度推导统一行距，换句时同一时长过渡。
    #[test]
    fn 统一行距与过渡() {
        // 当前 40、邻居 32、间距 9：中心到中心 = (40+32)/2 + 9 = 45。
        assert_eq!(row_step(40, 32, 9), 45.0);
        // 没有邻居时退化为当前行高 + 间距。
        assert_eq!(row_step(40, 40, 9), 49.0);
        let progress = scroll_progress(0.19, 0.38);
        assert_eq!(scroll_step(45.0, 55.0, 0.0), 45.0);
        assert_eq!(scroll_step(45.0, 55.0, 1.0), 55.0);
        assert!((scroll_step(45.0, 55.0, progress) - 50.0).abs() < 1e-6);
        // 行距变化时整列依然共用同一个整数行距。
        let step = scroll_step(45.0, 55.0, progress);
        let (base, step_px) = wheel_offsets(0.0, step);
        assert_eq!(base, 0);
        assert_eq!(step_px, 50);
        assert_eq!(slot_offset(base, step_px, 1), 50);
        assert_eq!(slot_offset(base, step_px, -1), -50);
    }

    /// 打断滚动时用旧槽位还原当前句相位：第一帧位置不跳。
    #[test]
    fn 打断滚动时按旧槽位换算起始滚动标量() {
        // 顺序往后翻：新当前句是旧布局的下一句（槽位 +1），旧静止滚动 0 →
        // 新起点 -1（整列从下方一行处滚上来）。
        assert_eq!(scroll_from_slot(1, 0.0), -1.0);
        // 顺序往前翻：新当前句是旧布局的上一句（槽位 -1）→ 新起点 +1。
        assert_eq!(scroll_from_slot(-1, 0.0), 1.0);
        // 滚动中途打断：旧标量已经走到 -0.5，新当前句当时在旧槽位 +1，
        // 第一帧相位 = +1 - (-1.5) = +2.5? 不：旧相位 = 槽位 - 旧标量 = 1.5，
        // 新起点 = -0.5 - 1 = -1.5，新相位 = 0 - (-1.5) = +1.5，与旧相位一致。
        let old_scroll = -0.5;
        let from = scroll_from_slot(1, old_scroll);
        assert_eq!(from, -1.5);
        assert_eq!(wheel_phase(0.0, from), 1.5);
        assert_eq!(wheel_phase(1.0, old_scroll), 1.5);
        // 没有可匹配旧行：按方向整叠平移一行后滑入。
        assert_eq!(scroll_from_direction(1), -1.0);
        assert_eq!(scroll_from_direction(-1), 1.0);
        assert_eq!(scroll_from_direction(-5), 1.0);
    }

    /// 多行面板高度只够一行时退回单行绘制；边界两侧都不跳字号。
    #[test]
    fn 多行高度只够一行时退回单行() {
        let font = 27;
        // 正常多行高度（8 × font）不触发。
        assert!(!single_line_fallback(font * 8, font));
        assert!(!single_line_fallback(font * 3 + 1, font));
        // 单行面板高度（2 × font）与 compact 收缩底线（3 × font）都走单行。
        assert!(single_line_fallback(font * 2, font));
        assert!(single_line_fallback(font * 3, font));
        assert!(single_line_fallback(font + 1, font));
        // 非正字号/高度不触发（没有可画的字号）。
        assert!(!single_line_fallback(0, font));
        assert!(!single_line_fallback(font * 3, 0));
        // 随高度只在阈值处切换：高度 1..=3*font 走单行，3*font+1 起回到多行。
        let mut transitions = Vec::new();
        let mut previous = single_line_fallback(0, font);
        for height in 1..=font * 8 {
            let current = single_line_fallback(height, font);
            if current != previous {
                transitions.push((height, current));
            }
            previous = current;
        }
        assert_eq!(transitions, vec![(1, true), (font * 3 + 1, false)]);
    }

    /// 「是否单行」只有一处判定：设置里的单行模式，或面板被压到放不下第二行
    /// （`height <= font * 3`）时都按单行表现。`update` 与 `draw` 用同一个结果，
    /// 不会出现「按单行画、却还在跑多行滑动」。
    #[test]
    fn 有效模式只判一次() {
        let font = 27;
        // 设置里的单行模式：与高度无关，永远是单行。
        assert_eq!(
            effective_mode(LyricsMode::SingleLine, font * 8, font),
            LyricsMode::SingleLine
        );
        assert_eq!(
            effective_mode(LyricsMode::SingleLine, 0, font),
            LyricsMode::SingleLine
        );
        // 多行设置：高度不超过 `font * 3` 时按单行表现，边界两侧分明。
        assert_eq!(
            effective_mode(LyricsMode::Scroll, font * 3, font),
            LyricsMode::SingleLine
        );
        assert_eq!(
            effective_mode(LyricsMode::Scroll, font * 3 + 1, font),
            LyricsMode::Scroll
        );
        assert_eq!(
            effective_mode(LyricsMode::Scroll, font * 8, font),
            LyricsMode::Scroll
        );
        // 高度/字号无效时按多行处理（没有可画的字号时不该误判成单行）。
        assert_eq!(
            effective_mode(LyricsMode::Scroll, 0, font),
            LyricsMode::Scroll
        );
        assert_eq!(
            effective_mode(LyricsMode::Scroll, font, 0),
            LyricsMode::Scroll
        );
    }

    /// 有效模式随高度只在阈值处切换一次，不来回跳。
    #[test]
    fn 有效模式随高度只切换一次() {
        let font = 27;
        let mut transitions = Vec::new();
        let mut previous = effective_mode(LyricsMode::Scroll, 0, font);
        for height in 1..=font * 8 {
            let current = effective_mode(LyricsMode::Scroll, height, font);
            if current != previous {
                transitions.push((height, current));
            }
            previous = current;
        }
        assert_eq!(
            transitions,
            vec![
                (1, LyricsMode::SingleLine),
                (font * 3 + 1, LyricsMode::Scroll)
            ]
        );
    }

    /// compact（面板放不下邻居行）时没有可滚的行，换句不该再上下滑动。
    ///
    /// 判定口径与多行排版（`Rows::new`）一致：高度不足 `font * 7`、
    /// 或可用宽度不足 `font * 8`。
    #[test]
    fn 面板放不下邻居行时判定为compact() {
        let font = 27;
        let wide = font * 20;
        // 高度边界：`font * 7` 刚好放得下邻居行。
        assert!(!compact_layout(font * 7, wide, font));
        assert!(compact_layout(font * 7 - 1, wide, font));
        assert!(compact_layout(font * 3, wide, font));
        // 宽度边界：可用宽度不足 `font * 8` 时也放不下邻居行。
        assert!(!compact_layout(font * 7, font * 8, font));
        assert!(compact_layout(font * 7, font * 8 - 1, font));
        // 字号无效时不判定（没有可排的字号）。
        assert!(!compact_layout(0, 0, 0));
    }
}
