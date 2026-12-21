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

/// 一行里四块矩形的排布：前置槽位、首行文字、行尾槽位、后续行。
///
/// 居中时按「前置槽位 + 间距 + 首行文字 + 间距 + 行尾槽位」的总宽居中，
/// 行尾槽位（尾音符）紧贴首行文字末尾，间距与前置那一侧沿用同一个 `gap`。
/// 尾槽位是独立的矩形：尾音符单独画，不参与逐字变暗。
pub fn inline_rects(
    [left, top, right, bottom]: [i32; 4],
    lead_width: i32,
    text_width: i32,
    trail_width: i32,
    gap: i32,
    first_height: i32,
    centered: bool,
) -> [[i32; 4]; 4] {
    let trail = if trail_width > 0 {
        gap + trail_width
    } else {
        0
    };
    let total = lead_width + gap + text_width + trail;
    let start = if centered {
        left + ((right - left - total) / 2).max(0)
    } else {
        left
    };
    let split = (top + first_height).min(bottom);
    let text_left = (start + lead_width + gap).min(right);
    let text_right = (text_left + text_width).min(right);
    let trail_left = (text_right + gap).min(right);
    let trail_right = (trail_left + trail_width).min(right);
    [
        [start, top, (start + lead_width).min(right), split],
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
}
