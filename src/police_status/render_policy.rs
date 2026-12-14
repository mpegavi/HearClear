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
}
