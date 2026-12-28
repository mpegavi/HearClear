//! HUD 帧耗时分段统计：排版（文字度量/断行）/ 绘制（paint/fill）/ 上屏
//! （UpdateLayeredWindow）三段分别计时，按帧聚合成直方图，再低频写给
//! `crate::trace`（事件 `hud.frame_timing`）。
//!
//! 输出策略：每 [SUMMARY_FRAMES] 帧才汇总一条事件（60fps 约 5 秒一条），
//! 绝不往 stdout 打印。单帧开销只有三段各一次 `Instant::now()` 与整数累加。
//! `HEARCLEAR_FRAME_TIMING=off` 可把统计整体关掉（此时超预算降级也停用）；
//! `HEARCLEAR_TRACE=off` 时不输出。

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

/// 三个分段在数组里的下标。
pub(super) const LAYOUT: usize = 0;
pub(super) const PAINT: usize = 1;
pub(super) const PRESENT: usize = 2;
const SEGMENTS: usize = 3;

/// 直方图分桶上界（微秒）；最后一桶收纳所有超过 16667µs 的样本。
const BUCKETS_US: [u64; 12] = [
    62, 125, 250, 500, 1000, 2000, 3000, 4000, 6000, 8000, 12000, 16667,
];
const BUCKET_COUNT: usize = BUCKETS_US.len() + 1;
/// 多少帧汇总一次（60fps 约 5 秒，120fps 约 2.5 秒）。
const SUMMARY_FRAMES: u32 = 300;

/// 是否启用统计。默认开启；`HEARCLEAR_FRAME_TIMING=off` 关闭。
fn configured() -> bool {
    static FLAG: OnceLock<bool> = OnceLock::new();
    *FLAG.get_or_init(|| {
        !std::env::var("HEARCLEAR_FRAME_TIMING").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        })
    })
}

#[derive(Clone)]
struct State {
    frames: u32,
    sum_ns: [u64; SEGMENTS],
    max_ns: [u64; SEGMENTS],
    hist: [[u32; BUCKET_COUNT]; SEGMENTS],
    /// 当前帧已经累计的三段耗时（纳秒），帧结束时清零。
    frame_total_ns: u64,
}

impl State {
    const fn new() -> Self {
        Self {
            frames: 0,
            sum_ns: [0; SEGMENTS],
            max_ns: [0; SEGMENTS],
            hist: [[0; BUCKET_COUNT]; SEGMENTS],
            frame_total_ns: 0,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::new()) };
}

fn bucket(ns: u64) -> usize {
    let us = ns / 1000;
    BUCKETS_US
        .iter()
        .position(|&bound| us <= bound)
        .unwrap_or(BUCKETS_US.len())
}

/// 记一段耗时（纳秒）。`segment` 取 [LAYOUT] / [PAINT] / [PRESENT]。
pub(super) fn record(segment: usize, elapsed_ns: u64) {
    if !configured() || segment >= SEGMENTS {
        return;
    }
    let _ = STATE.try_with(|state| {
        let mut state = state.borrow_mut();
        // 单帧异常值也照收，但先夹到 1 秒以内，避免瞬时抢占把平均值带偏。
        let value = elapsed_ns.min(1_000_000_000);
        state.sum_ns[segment] = state.sum_ns[segment].saturating_add(value);
        state.max_ns[segment] = state.max_ns[segment].max(value);
        state.frame_total_ns = state.frame_total_ns.saturating_add(value);
        let index = bucket(value);
        state.hist[segment][index] = state.hist[segment][index].saturating_add(1);
    });
}

/// 在计时区间里记时：`let t = Instant::now(); ...; record_since(PAINT, t);`
pub(super) fn record_since(segment: usize, started: Instant) {
    record(segment, started.elapsed().as_nanos() as u64);
}

/// 一帧结束：累计三段合计，到了汇总周期就把直方图写给 trace。返回本帧三段合计（纳秒）。
pub(super) fn finish_frame() -> u64 {
    if !configured() {
        return 0;
    }
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let total = state.frame_total_ns;
        state.frame_total_ns = 0;
        state.frames = state.frames.saturating_add(1);
        if state.frames >= SUMMARY_FRAMES {
            let snapshot = state.clone();
            state.frames = 0;
            state.sum_ns = [0; SEGMENTS];
            state.max_ns = [0; SEGMENTS];
            state.hist = [[0; BUCKET_COUNT]; SEGMENTS];
            drop(state);
            publish(&snapshot);
        }
        total
    })
}

/// 把一帧的汇总快照写成一条 trace 事件。只在全局 trace 启用时才真正输出。
fn publish(state: &State) {
    if !crate::trace::is_enabled() {
        return;
    }
    let frames = state.frames.max(1) as u64;
    let segment = |index: usize| {
        let avg = state.sum_ns[index] / frames / 1000;
        let max = state.max_ns[index] / 1000;
        let p95 = percentile_us(&state.hist[index], 95);
        serde_json::json!({ "avg_us": avg, "p95_us": p95, "max_us": max })
    };
    crate::trace::emit(
        "hud.frame_timing",
        serde_json::json!({
            "frames": frames,
            "layout_us": segment(LAYOUT),
            "paint_us": segment(PAINT),
            "present_us": segment(PRESENT),
            "hist_us": {
                "bounds": BUCKETS_US,
                "layout": state.hist[LAYOUT],
                "paint": state.hist[PAINT],
                "present": state.hist[PRESENT],
            },
        }),
    );
}

/// 从直方图取分位数对应的桶上界（微秒）。`percent` 取 0–100。
///
/// 分母用直方图自己的样本总数，不是帧总数：某一段不是每一帧都记录（没有字幕
/// 可排 / 没有上屏的帧不记 layout / paint / present），拿帧总数当分母时 `seen`
/// 永远到不了目标，p95 会一路落到兜底的最后一桶 16667——看起来像「95% 的帧都
/// 超预算」，实际只是样本比帧少。没有样本时返回 0。
fn percentile_us(hist: &[u32; BUCKET_COUNT], percent: u64) -> u64 {
    let total: u64 = hist.iter().map(|&count| u64::from(count)).sum();
    if total == 0 {
        return 0;
    }
    let target = (total * percent).div_ceil(100).max(1);
    let mut seen = 0u64;
    for (index, &count) in hist.iter().enumerate() {
        seen += u64::from(count);
        if seen >= target {
            return BUCKETS_US.get(index).copied().unwrap_or(16667);
        }
    }
    16667
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_uses_recorded_samples_not_frame_count() {
        // 300 帧里只有 118 帧记了 layout（其余帧没有字幕可排）：p95 应是这些
        // 样本的 95 分位（≤62µs 桶），而不是因为到不了 300×95% 落进最后一桶。
        let mut hist = [0u32; BUCKET_COUNT];
        hist[0] = 116;
        hist[1] = 1;
        hist[2] = 1;
        assert_eq!(percentile_us(&hist, 95), 62);
        // 唯一一个样本在 1ms 桶 → 95 分位就是那一桶。
        let mut one = [0u32; BUCKET_COUNT];
        one[4] = 1;
        assert_eq!(percentile_us(&one, 95), 1000);
        // 这一段这 300 帧一次都没记 → 0，不是 16667。
        assert_eq!(percentile_us(&[0u32; BUCKET_COUNT], 95), 0);
    }
}
