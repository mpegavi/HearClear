//! 警情卡的渲染调度策略（方案 V4 §04.2 / §04.3 / §04.4）。
//!
//! 这里只放"决策"，不放绘制：一次绘制尝试的结果、要不要重绘、什么时候可以
//! 提交绘制快照，都写成可单测的纯逻辑；Windows Overlay 只负责执行。
//!
//! 六件事必须分开看（方案 V4 §04.2）：
//!
//! 1. 事实内容变化——新情报、改写、撤销；
//! 2. 可见输出变化——文字、语气、块结构；
//! 3. 时间显示变化——时间桶文字；
//! 4. 布局变化——块顺序、列布局、行数；
//! 5. 动画运行状态——淡入、淡出、高亮、高度过渡；
//! 6. 实际绘制是否成功。
//!
//! 前四项决定"要不要重画"，第五项决定"要不要继续画"，第六项决定"能不能
//! 提交这一帧的快照"。

use std::time::{Duration, Instant};

/// 一次渲染尝试的结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RenderOutcome {
    /// 命中缓存，本帧没有绘制。
    ///
    /// 必须保留上一帧的绘制快照：既不能清空（否则下一帧会把还活着的行当成
    /// "被删除的行"推成幽灵行），也不能产生任何幽灵行。
    Skipped,
    /// 新画面已经成功提交到窗口。
    ///
    /// 只有这个结果允许更新绘制快照（行指纹、幽灵行、卡片内容、页数、高度）。
    Presented,
    /// 窗口当前不可见（面板透明、没有面板、或者已经退出）。
    ///
    /// 必须清掉视觉状态：行快照、幽灵行、动画时刻都作废，重新显示时不能
    /// 复用旧残影。
    Hidden,
    /// 绘制失败（Surface 建立失败或 present 失败）。
    ///
    /// 不能把没画成功的结果当成"上一帧"提交；保留上一次成功状态，下一帧重试。
    Failed,
}

impl RenderOutcome {
    // 渲染端当前直接 match 四个状态，这两个判断只在测试和后续接入点使用；
    // Windows 的 release 构建会看着它们没人调用，这里显式豁免。
    /// 只有真正把画面提交上去了，才允许更新绘制快照。
    #[allow(dead_code)]
    pub fn commits_snapshot(self) -> bool {
        matches!(self, RenderOutcome::Presented)
    }

    /// 窗口不可见时要清掉视觉状态，重新显示时不能复用旧残影。
    #[allow(dead_code)]
    pub fn resets_visual_state(self) -> bool {
        matches!(self, RenderOutcome::Hidden)
    }
}

/// 绘制快照的处置方式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SnapshotAction {
    /// 用这一帧的内容替换上一帧的快照。
    Commit,
    /// 原样保留上一帧的快照（这一帧没画成功，或者根本没画）。
    Keep,
    /// 清掉快照和视觉状态（窗口不可见）。
    Reset,
}

/// 一次渲染尝试之后，绘制快照该怎么处置（方案 V4 §04.3 / E02）。
///
/// 关键在 `Keep`：这一帧没画出来时，上一帧真正画过的行还留在屏幕上，
/// 快照就必须原样留着。把它清掉，下一帧会把还活着的行当成"被删除的行"
/// 推成幽灵行，在屏幕上闪一下。
pub fn snapshot_action(outcome: RenderOutcome) -> SnapshotAction {
    match outcome {
        RenderOutcome::Presented => SnapshotAction::Commit,
        RenderOutcome::Hidden => SnapshotAction::Reset,
        RenderOutcome::Skipped | RenderOutcome::Failed => SnapshotAction::Keep,
    }
}

/// 动画终态帧的调度状态。
///
/// 上一帧上屏时若动画还没结束，下一帧即使动画已经走完、内容也没有变化，
/// 也要再成功提交一次终态画面，之后才恢复按需重绘。失败或跳过的尝试不
/// 清除待提交状态，下一帧继续重试；隐藏窗口时随视觉状态一起清掉。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AnimationSettlement {
    pending: bool,
}

impl AnimationSettlement {
    /// 是否还欠一帧动画终态。
    pub fn pending(self) -> bool {
        self.pending
    }

    /// 这一帧要不要画：任何重绘原因成立，或者还欠一帧动画终态。
    pub fn redraw(self, reasons: RedrawReasons) -> bool {
        reasons.needs_redraw() || self.pending()
    }

    /// 一次绘制尝试之后更新状态。
    ///
    /// 提交成功时按本帧的动画运行状态更新；失败或跳过时保留待提交的终态帧，
    /// 隐藏窗口时清掉。
    pub fn after(&mut self, outcome: RenderOutcome, animation_active: bool) {
        match snapshot_action(outcome) {
            SnapshotAction::Commit => self.pending = animation_active,
            SnapshotAction::Reset => self.pending = false,
            SnapshotAction::Keep => {}
        }
    }
}

/// 重绘原因。四类变化互相独立，动画状态另算。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RedrawReasons {
    /// 事实内容变化：新事实、事实被改写或撤销。
    ///
    /// 只有它允许重放"新情报"高亮；自然老化、重新确认、时间桶变化都不算。
    pub content_changed: bool,
    /// 可见输出变化：文字、语气、块标签变了。
    pub visible_changed: bool,
    /// 时间显示变化：时间桶文字变了。
    pub temporal_changed: bool,
    /// 布局变化：块顺序、列布局、行数变了。
    pub layout_changed: bool,
    /// 动画还在跑：淡入、淡出、高亮、高度过渡都没结束。
    pub animation_active: bool,
}

impl RedrawReasons {
    /// 任何一种原因成立都要重绘。
    pub fn needs_redraw(self) -> bool {
        self.content_changed
            || self.visible_changed
            || self.temporal_changed
            || self.layout_changed
            || self.animation_active
    }

    /// 只有事实内容变化才允许重放"新情报"高亮。
    pub fn replays_highlight(self) -> bool {
        self.content_changed
    }
}

/// 一行在屏幕上的快照：身份、文字、纵坐标。
pub type RowSnapshot = (u64, String, i32);

/// 一条逻辑情报（一条 `DisplayLine`）在卡片里的占用。
///
/// 折行后的多个视觉行仍然算一条情报：卡片裁剪的是情报，不是视觉行
/// （方案 V4 §04.3 / E16）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogicalLine {
    /// 这条情报的稳定标识。
    pub id: u64,
    /// 重要程度：数字小的更重要（0 最要紧）。
    pub priority: u8,
    /// 这条情报占的高度（折行后的全部行）。
    pub height: i32,
}

/// 这一屏放得下哪些情报，返回它们在 `lines` 里的下标。
///
/// - 整条裁剪：一条情报要么整条显示，要么整条不显示，绝不显示半截。
/// - 跨区域按 `priority` 取舍：后面区域里更重要的情报，可以顶掉前面区域里
///   不那么重要的情报（方案 V4 §04.3 / D-08 / E16）。
pub fn select_visible_lines(lines: &[LogicalLine], capacity: i32) -> Vec<usize> {
    if lines.is_empty() {
        return Vec::new();
    }
    let total: i32 = lines.iter().map(|line| line.height.max(0)).sum();
    if total <= capacity {
        return (0..lines.len()).collect();
    }
    // 按重要性优先贪心选择：先试更重要的（priority 小优先，同级按原始
    // 顺序），放得下就选，放不下再试后面的；最后按原始顺序输出，保证
    // 渲染顺序稳定。这样后面的重要情报不会因为前面次要情报占位而被
    // 永久折叠，小条目也能利用大条目留下/占不下的剩余高度。
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by_key(|&index| (lines[index].priority, index));
    let mut kept: Vec<usize> = Vec::new();
    let mut used = 0;
    for index in order {
        let height = lines[index].height.max(0);
        if used + height > capacity {
            continue;
        }
        used += height;
        kept.push(index);
    }
    kept.sort_unstable();
    kept
}

/// 没显示出来的情报条数（「还有 N 条」里的 N）。
///
/// N 数的是情报条数，不是折行后的视觉行数（方案 V4 §04.3 / E16）。
#[allow(dead_code)] // 渲染端按页直接算；契约与测试仍用这条。
pub fn remaining_count(lines: &[LogicalLine], visible: &[usize]) -> usize {
    lines.len().saturating_sub(visible.len())
}

/// 找出"真的被删掉了"的行。
///
/// 判定用行的身份（背后的事实），不用行号，也不用"上一帧有没有画出来"：
/// 前面插入一行不会让后面的行被误判成删除，某一帧被跳过也不会凭空冒出一堆
/// 幽灵行（方案 V4 §04.3 / E02）。
pub fn removed_rows(previous: &[RowSnapshot], live: &[u64]) -> Vec<RowSnapshot> {
    previous
        .iter()
        .filter(|(identity, _, _)| !live.contains(identity))
        .cloned()
        .collect()
}

/// 取出还要继续淡出的幽灵行。
///
/// 超过淡出时长的行不再画，避免残影永久停留（方案 V4 §04.3）。
pub fn active_ghosts(
    ghosts: &[(String, i32, Instant)],
    now: Instant,
    fade: Duration,
) -> Vec<(String, i32, Instant)> {
    ghosts
        .iter()
        .filter(|(_, _, since)| now.saturating_duration_since(*since) < fade)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_animation_presents_the_terminal_frame_once() {
        let mut settlement = AnimationSettlement::default();
        let start = Instant::now();
        // 动画第一帧：上屏时动画仍在跑。
        let running = RedrawReasons {
            animation_active: true,
            ..RedrawReasons::default()
        };
        assert!(settlement.redraw(running));
        settlement.after(RenderOutcome::Presented, true);
        assert!(settlement.pending());
        // 时钟跳到动画结束之后：没有任何内容变化，也要再提交一帧终态。
        let now = start + Duration::from_millis(2_000);
        assert!(now.duration_since(start) > Duration::from_millis(700));
        let finished = RedrawReasons::default();
        assert!(settlement.redraw(finished));
        settlement.after(RenderOutcome::Presented, false);
        assert!(!settlement.pending());
        // 终态提交之后恢复按需重绘，不会永久重绘。
        for _ in 0..32 {
            assert!(!settlement.redraw(finished));
            settlement.after(RenderOutcome::Skipped, false);
            assert!(!settlement.pending());
        }
    }

    #[test]
    fn a_failed_terminal_frame_is_retried_until_it_is_presented() {
        let mut settlement = AnimationSettlement::default();
        let running = RedrawReasons {
            animation_active: true,
            ..RedrawReasons::default()
        };
        settlement.after(RenderOutcome::Presented, running.animation_active);
        let finished = RedrawReasons::default();
        // 终态那一帧 present 失败：下一帧仍要画。
        assert!(settlement.redraw(finished));
        settlement.after(RenderOutcome::Failed, false);
        assert!(settlement.pending());
        assert!(settlement.redraw(finished));
        settlement.after(RenderOutcome::Failed, false);
        assert!(settlement.pending());
        settlement.after(RenderOutcome::Presented, false);
        assert!(!settlement.pending());
        assert!(!settlement.redraw(finished));
    }

    #[test]
    fn a_failed_frame_mid_animation_keeps_the_settlement_pending() {
        let mut settlement = AnimationSettlement::default();
        let running = RedrawReasons {
            animation_active: true,
            ..RedrawReasons::default()
        };
        settlement.after(RenderOutcome::Presented, true);
        settlement.after(RenderOutcome::Failed, true);
        assert!(settlement.pending());
        settlement.after(RenderOutcome::Skipped, true);
        assert!(settlement.pending());
        // 隐藏窗口清掉视觉状态，不留下待提交帧。
        settlement.after(RenderOutcome::Hidden, true);
        assert!(!settlement.pending());
        assert!(!settlement.redraw(RedrawReasons::default()));
        assert!(settlement.redraw(running));
    }

    #[test]
    fn only_a_presented_frame_commits_the_snapshot() {
        assert!(RenderOutcome::Presented.commits_snapshot());
        assert!(!RenderOutcome::Skipped.commits_snapshot());
        assert!(!RenderOutcome::Failed.commits_snapshot());
        assert!(!RenderOutcome::Hidden.commits_snapshot());
    }

    #[test]
    fn a_hidden_window_resets_the_visual_state() {
        assert!(RenderOutcome::Hidden.resets_visual_state());
        assert!(!RenderOutcome::Skipped.resets_visual_state());
        assert!(!RenderOutcome::Failed.resets_visual_state());
        assert!(!RenderOutcome::Presented.resets_visual_state());
    }

    #[test]
    fn an_aging_fact_does_not_replay_the_highlight() {
        let reasons = RedrawReasons {
            visible_changed: true,
            temporal_changed: true,
            ..RedrawReasons::default()
        };
        // 文字或时间桶变了要重画，但不能当成"新情报"重新高亮。
        assert!(reasons.needs_redraw());
        assert!(!reasons.replays_highlight());
    }

    #[test]
    fn a_stable_card_needs_no_redraw() {
        let reasons = RedrawReasons::default();
        assert!(!reasons.needs_redraw());
        assert!(!reasons.replays_highlight());
    }

    #[test]
    fn a_running_animation_keeps_the_frame_alive() {
        let reasons = RedrawReasons {
            animation_active: true,
            ..RedrawReasons::default()
        };
        assert!(reasons.needs_redraw());
        assert!(!reasons.replays_highlight());
    }

    #[test]
    fn only_a_new_fact_replays_the_highlight() {
        let reasons = RedrawReasons {
            content_changed: true,
            ..RedrawReasons::default()
        };
        assert!(reasons.needs_redraw());
        assert!(reasons.replays_highlight());
    }

    #[test]
    fn a_skipped_frame_keeps_the_previous_snapshot() {
        // 命中缓存、没画这一帧：上一帧画过的行还留在屏幕上，快照必须原样留着。
        assert_eq!(
            snapshot_action(RenderOutcome::Skipped),
            SnapshotAction::Keep
        );
    }

    #[test]
    fn a_failed_frame_keeps_the_previous_snapshot() {
        // 画失败：这一帧没提交，不能拿它当"上一帧"，下一帧重试。
        assert_eq!(snapshot_action(RenderOutcome::Failed), SnapshotAction::Keep);
    }

    #[test]
    fn a_presented_frame_commits_the_new_snapshot() {
        assert_eq!(
            snapshot_action(RenderOutcome::Presented),
            SnapshotAction::Commit
        );
    }

    #[test]
    fn a_hidden_window_resets_the_snapshot() {
        assert_eq!(
            snapshot_action(RenderOutcome::Hidden),
            SnapshotAction::Reset
        );
    }

    #[test]
    fn a_row_that_is_still_there_is_not_removed() {
        let previous: Vec<RowSnapshot> =
            vec![(1, "位置".to_owned(), 10), (2, "载具".to_owned(), 30)];
        assert!(removed_rows(&previous, &[1, 2]).is_empty());
    }

    #[test]
    fn a_row_whose_fact_disappeared_is_removed() {
        let previous: Vec<RowSnapshot> =
            vec![(1, "位置".to_owned(), 10), (2, "载具".to_owned(), 30)];
        let removed = removed_rows(&previous, &[1]);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].1, "载具");
        assert_eq!(removed[0].2, 30, "淡出要留在原来的位置");
    }

    #[test]
    fn inserting_a_row_in_front_does_not_remove_the_rows_behind_it() {
        // 身份是事实身份，不是行号：新行插在前面，后面的行身份不变。
        let previous: Vec<RowSnapshot> = vec![(7, "载具".to_owned(), 30)];
        assert!(removed_rows(&previous, &[3, 7]).is_empty());
    }

    #[test]
    fn the_same_card_drawn_ten_times_leaves_no_ghost_behind() {
        // 方案 V4 §04.5：同一张卡连续画十次，不该多出一行幽灵。
        let mut previous: Vec<RowSnapshot> = vec![(1, "位置".to_owned(), 10)];
        for _ in 0..10 {
            let removed = removed_rows(&previous, &[1]);
            assert!(removed.is_empty(), "同一张卡不该产生幽灵行");
            previous = vec![(1, "位置".to_owned(), 10)];
        }
    }

    #[test]
    fn a_ghost_stops_being_drawn_after_its_fade() {
        let start = Instant::now();
        let ghosts = vec![("旧行".to_owned(), 10, start)];
        assert_eq!(
            active_ghosts(&ghosts, start, Duration::from_millis(220)).len(),
            1
        );
        assert!(active_ghosts(
            &ghosts,
            start + Duration::from_millis(300),
            Duration::from_millis(220)
        )
        .is_empty());
    }

    #[test]
    fn a_line_is_kept_whole() {
        let lines = [
            LogicalLine {
                id: 1,
                priority: 0,
                height: 10,
            },
            LogicalLine {
                id: 2,
                priority: 0,
                height: 10,
            },
            LogicalLine {
                id: 3,
                priority: 0,
                height: 10,
            },
        ];
        // 放得下两条：第三条整条不显示，不显示半截。
        assert_eq!(select_visible_lines(&lines, 25), vec![0, 1]);
        assert_eq!(
            remaining_count(&lines, &select_visible_lines(&lines, 25)),
            1
        );
    }

    #[test]
    fn the_remaining_count_counts_facts_not_visual_rows() {
        let lines = [
            LogicalLine {
                id: 1,
                priority: 0,
                height: 30,
            },
            LogicalLine {
                id: 2,
                priority: 0,
                height: 30,
            },
        ];
        let visible = select_visible_lines(&lines, 30);
        assert_eq!(visible, vec![0]);
        assert_eq!(remaining_count(&lines, &visible), 1);
    }

    #[test]
    fn a_more_important_fact_from_a_later_area_takes_the_place_of_a_less_important_one() {
        let lines = [
            LogicalLine {
                id: 1,
                priority: 5,
                height: 10,
            },
            LogicalLine {
                id: 2,
                priority: 1,
                height: 10,
            },
        ];
        // 前一条次要、后一条更要：只放得下一条时留更要的那条。
        assert_eq!(select_visible_lines(&lines, 10), vec![1]);
    }

    #[test]
    fn an_urgent_line_is_not_folded_because_an_earlier_candidate_cannot_fit() {
        let lines = [
            LogicalLine {
                id: 1,
                priority: 3,
                height: 4,
            },
            LogicalLine {
                id: 2,
                priority: 1,
                height: 10,
            },
            LogicalLine {
                id: 3,
                priority: 2,
                height: 6,
            },
            LogicalLine {
                id: 4,
                priority: 0,
                height: 4,
            },
        ];
        // 放得下两条 4：最重要的第 4 条必须留下，不能被更大但放不下的
        // 第 2 条卡住；返回顺序仍按原始行序。
        assert_eq!(select_visible_lines(&lines, 8), vec![0, 3]);
    }
}
