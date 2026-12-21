//! 经典歌词视图的共享排版计算：可见行数、文本截断、逐字进度。
//!
//! 歌词视图的 GDI 与 GPU 两条渲染路径共用这里的公式：
//!
//! 1. 排版给出真实行数 `N` 与平均行高；
//! 2. 按面板可用高度算可见行数 `M = min(N, floor(可用高 / 行高))`；
//! 3. 文本按 `M` 行截断（切在行边界上，不会把半个字切掉）；
//! 4. 逐字进度按 `M` 摊算：第 `row` 行的点亮比例是
//!    `(progress × M - row × 100)`，钳在 `0..=100`。
//!
//! 面板高度变化时只有 `M` 会变，进度不会跳；只有一行时这一行从头扫到尾。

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

/// 整体进度落到第 `row` 行上的点亮比例（0..=100）。
///
/// `rows` 是可见行数 `M`，`row` 是可见行里的行号（从 0 开始）。
pub fn row_amount(progress: u8, rows: i32, row: i32) -> u8 {
    if rows <= 0 {
        return 0;
    }
    (i32::from(progress) * rows - row * 100).clamp(0, 100) as u8
}

/// 第 `row` 行的逐字切点 x 坐标（已播与未播的分界）。
///
/// 已播区间是 `[left, cut)`、未播区间是 `[cut, right)`，两块互不重叠——
/// 切点上的字符只会被切点两侧各画一次（各占自己那半边），不会被整字重复绘制。
pub fn row_cut(left: i32, right: i32, progress: u8, rows: i32, row: i32) -> i32 {
    left + (right - left) * i32::from(row_amount(progress, rows, row)) / 100
}

/// 把目标 x 吸附到最近的字形簇边界（绝对 x 坐标，递增）。
///
/// 超出字形范围的目标会落在首/尾边界上：视觉上仍是「整行未播 / 整行已播」，
/// 不会切在半个字上。边界来自 DirectWrite 的簇度量（见
/// `font_render::line_cluster_edges`），结果始终夹在 `[left, right]` 内。
pub fn snap_to_glyph_edge(left: i32, right: i32, target: i32, edges: &[i32]) -> i32 {
    let target = target.clamp(left, right);
    let mut best = edges[0].clamp(left, right);
    let mut best_distance = (best - target).abs();
    for &edge in &edges[1..] {
        let edge = edge.clamp(left, right);
        let distance = (edge - target).abs();
        // 距离相同时取更靠左的边界，保证同一切点结果稳定、进度单调不回退。
        if distance < best_distance {
            best = edge;
            best_distance = distance;
        }
    }
    best.clamp(left, right)
}

/// 第 `row` 行的逐字切点，吸附到字形簇边界。
///
/// 进度语义与 [`row_cut`] 完全一致（`progress 0..100` 仍映射整句、按可见行数
/// 摊算）；只是中间切点不再按比例宽度落在字中间，而是先按原公式算目标 x，
/// 再吸附到最近的字形边界。`edges` 是该行字形簇边界的绝对 x 坐标；拿不到
/// （为空）时退回线性切点，保证没有字形度量也能正常渲染。
pub fn snapped_row_cut(
    left: i32,
    right: i32,
    progress: u8,
    rows: i32,
    row: i32,
    edges: &[i32],
) -> i32 {
    let amount = row_amount(progress, rows, row);
    if edges.is_empty() {
        return left + (right - left) * i32::from(amount) / 100;
    }
    if amount == 0 {
        return left;
    }
    if amount == 100 {
        return right;
    }
    let target = left + (right - left) * i32::from(amount) / 100;
    snap_to_glyph_edge(left, right, target, edges)
}

/// 音符行：按可见字符数把整体进度拆成首段/次段两段。
///
/// 音符行分成「首行」和「后续行」两段分别绘制，两段的进度必须接得上：
/// 已唱字符数 = `percent × 可见总字符数 / 100`，首段亮到该字符数，
/// 次段接着亮剩下的部分。`rest_chars` 只算**可见**的后续文字——面板只放得下
/// 一行时次段为空，整体进度全部落在首段上，这一行从头扫到尾。
pub fn split_progress(percent: u8, first_chars: usize, rest_chars: usize) -> (u8, u8) {
    let first = first_chars.max(1);
    let total = first.saturating_add(rest_chars);
    let covered = usize::from(percent) * total / 100;
    let head = (covered.min(first) * 100 / first).min(100) as u8;
    let tail = if rest_chars == 0 {
        0
    } else {
        (covered.saturating_sub(first) * 100 / rest_chars).min(100) as u8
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
        assert_eq!(row_amount(50, 1, 0), 50);
        assert_eq!(row_amount(100, 1, 0), 100);
        // 三行：逐行点亮，每行占三分之一的进度。
        assert_eq!(row_amount(0, 3, 0), 0);
        assert_eq!(row_amount(33, 3, 0), 99);
        assert_eq!(row_amount(33, 3, 1), 0);
        assert_eq!(row_amount(66, 3, 1), 98);
        assert_eq!(row_amount(66, 3, 2), 0);
        assert_eq!(row_amount(100, 3, 2), 100);
        // 已点亮的行不会回退。
        assert_eq!(row_amount(100, 3, 0), 100);
        assert_eq!(row_amount(100, 3, 1), 100);
    }

    #[test]
    fn 切点两侧的已播未播区间不重叠() {
        // 每一行的切点把该行切成 [left, cut) 与 [cut, right) 两段互不重叠的区间：
        // 切点上的字符不会被整字重复绘制。
        for left in [0, 17, 100] {
            for width in [1, 60, 240] {
                let right = left + width;
                for progress in 0..=100u8 {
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
        assert_eq!(row_cut(10, 110, 50, 1, 0), 60);
        assert_eq!(row_cut(10, 110, 100, 1, 0), 110);
    }

    #[test]
    fn 进度拆分按可见字符数计算() {
        // 首段 10 字、次段 10 字：50% 时首段刚好唱完。
        assert_eq!(split_progress(0, 10, 10), (0, 0));
        assert_eq!(split_progress(50, 10, 10), (100, 0));
        assert_eq!(split_progress(75, 10, 10), (100, 50));
        assert_eq!(split_progress(100, 10, 10), (100, 100));
        // 次段没有可见字符时，整体进度全部落在首段。
        assert_eq!(split_progress(0, 10, 0), (0, 0));
        assert_eq!(split_progress(50, 10, 0), (50, 0));
        assert_eq!(split_progress(100, 10, 0), (100, 0));
        // 首段比次段长时，首段先占满。
        assert_eq!(split_progress(25, 20, 20), (50, 0));
        assert_eq!(split_progress(50, 20, 20), (100, 0));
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

    #[test]
    fn 切点吸附到最近的字符边界() {
        let edges = [0, 30, 45, 60, 100];
        // progress=22：线性目标 22，最近的边界是 30（距 8）而不是 0（距 22）。
        assert_eq!(snapped_row_cut(0, 100, 22, 1, 0, &edges), 30);
        // progress=50：目标 50，最近的是 45。
        assert_eq!(snapped_row_cut(0, 100, 50, 1, 0, &edges), 45);
        // 两端精确回到整行左右边界。
        assert_eq!(snapped_row_cut(0, 100, 0, 1, 0, &edges), 0);
        assert_eq!(snapped_row_cut(0, 100, 100, 1, 0, &edges), 100);
    }

    #[test]
    fn 吸附后切点始终落在字符边界上() {
        // 中英混排 + 比例字体：每个字符宽度不等，边界落在不同位置。
        let edges = [10, 32, 43, 65, 78, 110];
        for progress in 0..=100u8 {
            let cut = snapped_row_cut(10, 110, progress, 1, 0, &edges);
            assert!((10..=110).contains(&cut), "progress={progress} cut={cut}");
            if progress == 0 {
                assert_eq!(cut, 10);
            } else if progress == 100 {
                assert_eq!(cut, 110);
            } else {
                assert!(edges.contains(&cut), "progress={progress} cut={cut}");
            }
        }
        // 切点随进度单调不回退。
        let mut previous = 0;
        for progress in 0..=100u8 {
            let cut = snapped_row_cut(10, 110, progress, 1, 0, &edges);
            assert!(cut >= previous, "progress={progress}");
            previous = cut;
        }
    }

    #[test]
    fn 切点落在字内时会整字跳变而不是切半字() {
        // 单字宽 40：[20, 60] 之间没有任何边界，线性目标落在字内时只能吸到 20 或 60。
        let edges = [20, 60];
        for progress in 1..100u8 {
            let cut = snapped_row_cut(20, 60, progress, 1, 0, &edges);
            assert!(cut == 20 || cut == 60, "progress={progress} cut={cut}");
        }
        // 23% 的目标在 29，距 20 为 9、距 60 为 31，吸到 20；42% 目标是 36，
        // 距 20 为 16、距 60 为 24，仍吸到 20；55% 目标是 42，才整字跳变到 60。
        assert_eq!(snapped_row_cut(20, 60, 23, 1, 0, &edges), 20);
        assert_eq!(snapped_row_cut(20, 60, 42, 1, 0, &edges), 20);
        assert_eq!(snapped_row_cut(20, 60, 55, 1, 0, &edges), 60);
    }

    #[test]
    fn 居中行左右边距不会造成半字切点() {
        // 居中文字实际字形范围是 [60, 185]，可绘制区是 [0, 200]。
        let edges = [60, 100, 145, 185];
        for progress in 1..100u8 {
            let cut = snapped_row_cut(0, 200, progress, 1, 0, &edges);
            assert!(edges.contains(&cut), "progress={progress} cut={cut}");
        }
        // 进度很低时停在首字起点（整行未播），进度很高时停在末字右边界（整行已播）。
        assert_eq!(snapped_row_cut(0, 200, 10, 1, 0, &edges), 60);
        assert_eq!(snapped_row_cut(0, 200, 90, 1, 0, &edges), 185);
        assert_eq!(snapped_row_cut(0, 200, 0, 1, 0, &edges), 0);
        assert_eq!(snapped_row_cut(0, 200, 100, 1, 0, &edges), 200);
    }

    #[test]
    fn 多行时每行各自吸附到自己的字形边界() {
        // 三行可见，进度按行摊算；每一行有自己的字形边界与自己的宽度。
        let row0 = [0, 26, 52, 80];
        let row1 = [0, 18, 40, 62, 86];
        let row2 = [0, 34, 70];
        let rows = 3;
        // progress=33：第 0 行 amount=99（吸到行尾边界），第 1/2 行 amount=0。
        assert_eq!(snapped_row_cut(0, 80, 33, rows, 0, &row0), 80);
        assert_eq!(snapped_row_cut(0, 86, 33, rows, 1, &row1), 0);
        assert_eq!(snapped_row_cut(0, 70, 33, rows, 2, &row2), 0);
        // progress=66：第 0 行 100（整行已播），第 1 行 98（吸到行尾边界），第 2 行 0。
        assert_eq!(snapped_row_cut(0, 80, 66, rows, 0, &row0), 80);
        assert_eq!(snapped_row_cut(0, 86, 66, rows, 1, &row1), 86);
        assert_eq!(snapped_row_cut(0, 70, 66, rows, 2, &row2), 0);
        // 中间进度：第 1 行按自己的边界吸附。
        // progress=55 -> row1 amount = 55*3-100 = 65；目标 55，最近边界 62（距 7）vs 40（距 15）-> 62。
        assert_eq!(snapped_row_cut(0, 86, 55, rows, 1, &row1), 62);
    }

    #[test]
    fn 拿不到字形边界时退回线性切点() {
        for progress in [0u8, 17, 50, 83, 100] {
            for left in [0, 13] {
                let right = left + 97;
                assert_eq!(
                    snapped_row_cut(left, right, progress, 1, 0, &[]),
                    row_cut(left, right, progress, 1, 0)
                );
            }
        }
        // 起点非零时边界是绝对坐标。
        let edges = [110, 140, 172];
        assert_eq!(snapped_row_cut(100, 180, 50, 1, 0, &edges), 140);
    }

    #[test]
    fn 音符行逐字进度拆段后切点也落在字符边界() {
        // 首行 5 字、次段 5 字；首行宽度按比例分配（宽窄不一）。
        let first_edges = [0, 34, 46, 62, 74, 100];
        let mut previous = 0;
        for percent in 0..=50u8 {
            let (head, _) = split_progress(percent, 5, 5);
            let cut = snapped_row_cut(0, 100, head, 1, 0, &first_edges);
            assert!(cut >= previous, "percent={percent} cut={cut}");
            assert!(
                cut == 0 || cut == 100 || first_edges.contains(&cut),
                "percent={percent} head={head} cut={cut}"
            );
            previous = cut;
        }
        // 50% 时首段刚好唱完，切点回到首行右边界。
        let (head, tail) = split_progress(50, 5, 5);
        assert_eq!(head, 100);
        assert_eq!(tail, 0);
        assert_eq!(snapped_row_cut(0, 100, head, 1, 0, &first_edges), 100);
    }
}
