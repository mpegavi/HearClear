//! 呈现与设备恢复策略：GPU 呈现结果分类、设备丢失分类、重建退避/上限，
//! 以及「这一帧要不要画」的动画判据。
//!
//! 这里只放纯逻辑，不依赖 Windows 类型，macOS 上也能直接单测；
//! Windows 侧（`plugin/gpu.rs`、`plugin/overlay.rs`）只负责把 HRESULT 和
//! 窗口状态翻译成这里的输入，再按返回的决策执行。

use std::time::Duration;

/// `DXGI_ERROR_DEVICE_REMOVED`
pub const HR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
/// `DXGI_ERROR_DEVICE_RESET`
pub const HR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
/// `DXGI_ERROR_DEVICE_HUNG`
pub const HR_DEVICE_HUNG: i32 = 0x887A_0006u32 as i32;
/// `D2DERR_RECREATE_TARGET`
pub const HR_RECREATE_TARGET: i32 = 0x8899_000Cu32 as i32;
/// `DXGI_ERROR_WAS_STILL_DRAWING`：上一帧还在队列里，本帧未提交。
pub const HR_WAS_STILL_DRAWING: i32 = 0x887A_000Au32 as i32;

/// 一次 GPU 失败的分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceFault {
    /// 设备丢失：drop 旧设备与交换链后重建即可恢复。
    Recoverable,
    /// 其它错误：按现有逻辑退回 GDI。
    Fatal,
}

/// 把 HRESULT 错误码分成可恢复（设备丢失）与致命两类。
///
/// 可恢复集合与 Direct3D/Direct2D 的设备丢失口径一致：
/// `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET` /
/// `DXGI_ERROR_DEVICE_HUNG` / `D2DERR_RECREATE_TARGET`。
pub fn classify_device_fault(code: i32) -> DeviceFault {
    match code {
        HR_DEVICE_REMOVED | HR_DEVICE_RESET | HR_DEVICE_HUNG | HR_RECREATE_TARGET => {
            DeviceFault::Recoverable
        }
        _ => DeviceFault::Fatal,
    }
}

/// 一次 GPU Present（或绘制提交）的结果分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    /// 本帧已提交。
    Presented,
    /// 本帧没提交但不失败（`DXGI_ERROR_WAS_STILL_DRAWING`），下一帧再试。
    Retry,
    /// 设备丢失：走设备/交换链重建。
    Recoverable,
    /// 其它失败：退回 GDI。
    Fatal,
}

/// 把 Present 返回的 HRESULT 翻译成呈现结果。
///
/// `0` 与所有成功码（`>= 0`，例如 `DXGI_STATUS_OCCLUDED`）都算已提交；
/// `WAS_STILL_DRAWING` 算本帧跳过；设备丢失码走重建；其余按失败处理。
pub fn classify_present_code(code: i32) -> PresentOutcome {
    if code >= 0 {
        return PresentOutcome::Presented;
    }
    if code == HR_WAS_STILL_DRAWING {
        return PresentOutcome::Retry;
    }
    match classify_device_fault(code) {
        DeviceFault::Recoverable => PresentOutcome::Recoverable,
        DeviceFault::Fatal => PresentOutcome::Fatal,
    }
}

/// 30 秒滑动窗口内允许的连续重建尝试次数。
pub const REBUILD_WINDOW: Duration = Duration::from_secs(30);
/// 30 秒窗口内超过这个次数就退回 GDI。
pub const MAX_REBUILDS_PER_WINDOW: usize = 3;
/// 连续重建失败达到这个次数就退回 GDI。
pub const MAX_CONSECUTIVE_FAILURES: u32 = 2;
/// 重建失败后的首次退避间隔，之后按失败次数翻倍。
pub const BASE_REBUILD_BACKOFF: Duration = Duration::from_millis(400);
/// 重建退避的上限。
pub const MAX_REBUILD_BACKOFF: Duration = Duration::from_secs(4);

/// 一次重建请求的处理结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebuildDecision {
    /// 可以尝试重建。
    Attempt,
    /// 退避还没到，先跳过这次重建，下一帧再看。
    Backoff,
    /// 连续失败或窗口内次数用尽：退回 GDI。
    Exhausted,
}

/// 设备重建的退避与次数上限。
///
/// 时间用单调纳秒（调用方传入 `Instant` 相对起点的纳秒数），方便纯逻辑单测。
#[derive(Clone, Debug)]
pub struct RebuildLimiter {
    window_ns: u64,
    max_attempts: usize,
    max_failures: u32,
    base_backoff_ns: u64,
    max_backoff_ns: u64,
    attempts_ns: Vec<u64>,
    failures: u32,
    last_failure_ns: Option<u64>,
}

impl Default for RebuildLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RebuildLimiter {
    pub fn new() -> Self {
        Self::with_limits(
            REBUILD_WINDOW,
            MAX_REBUILDS_PER_WINDOW,
            MAX_CONSECUTIVE_FAILURES,
            BASE_REBUILD_BACKOFF,
            MAX_REBUILD_BACKOFF,
        )
    }

    pub fn with_limits(
        window: Duration,
        max_attempts: usize,
        max_failures: u32,
        base_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        Self {
            window_ns: window.as_nanos() as u64,
            max_attempts: max_attempts.max(1),
            max_failures: max_failures.max(1),
            base_backoff_ns: base_backoff.as_nanos() as u64,
            max_backoff_ns: max_backoff.as_nanos() as u64,
            attempts_ns: Vec::new(),
            failures: 0,
            last_failure_ns: None,
        }
    }

    /// 当前是否还有重建额度。
    pub fn decide(&mut self, now_ns: u64) -> RebuildDecision {
        self.prune(now_ns);
        if self.failures >= self.max_failures || self.attempts_ns.len() >= self.max_attempts {
            return RebuildDecision::Exhausted;
        }
        if let Some(last) = self.last_failure_ns {
            let shift = self.failures.saturating_sub(1).min(3);
            let backoff = self
                .base_backoff_ns
                .saturating_mul(1u64 << shift)
                .min(self.max_backoff_ns);
            if now_ns < last.saturating_add(backoff) {
                return RebuildDecision::Backoff;
            }
        }
        RebuildDecision::Attempt
    }

    /// 记下一次真正开始的重建尝试。
    pub fn begin_attempt(&mut self, now_ns: u64) {
        self.prune(now_ns);
        self.attempts_ns.push(now_ns);
    }

    /// 重建成功：连续失败清零，但窗口内的尝试次数仍保留。
    pub fn record_success(&mut self) {
        self.failures = 0;
        self.last_failure_ns = None;
    }

    /// 重建失败：累计连续失败次数并记录退避起点。
    pub fn record_failure(&mut self, now_ns: u64) {
        self.failures = self.failures.saturating_add(1);
        self.last_failure_ns = Some(now_ns);
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    fn prune(&mut self, now_ns: u64) {
        let window = self.window_ns;
        self.attempts_ns
            .retain(|&started| now_ns.saturating_sub(started) < window);
    }
}

/// 这一帧的绘制输入：内容是否变了、动画是否在跑、是否有未提交的重试。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FrameActivity {
    /// 本帧有新内容（状态变化或缓存未命中）。
    pub content_changed: bool,
    /// 时间驱动的动画还在跑（滑入、淡入淡出、过渡、切句）。
    pub animating: bool,
    /// 上一帧 Present 返回过 `WAS_STILL_DRAWING`，本帧要重试提交。
    pub present_deferred: bool,
}

/// 这一帧该做什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAction {
    /// 静止且无变化：不 build、不 clear、不 present，等下一次状态变化或定时器。
    Skip,
    /// 有新内容或动画在跑：按节拍绘制并提交。
    Draw,
    /// 上一帧没提交成功：尽快重试 Present。
    Retry,
}

/// 动画「在跑」的判据：时间驱动的动画还在进行，或者还欠一帧动画终态。
///
/// 单纯的内容变化不算动画（它走 `content_changed`），避免静止字幕因为
/// 一次文字更新就被当成持续动画反复提交。
pub fn animation_running(time_driven: bool, settlement_pending: bool) -> bool {
    time_driven || settlement_pending
}

/// 把本帧的活动状态映射成动作：重试优先于绘制，绘制优先于跳过。
pub fn frame_action(activity: FrameActivity) -> FrameAction {
    if activity.present_deferred {
        FrameAction::Retry
    } else if activity.content_changed || activity.animating {
        FrameAction::Draw
    } else {
        FrameAction::Skip
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> u64 {
        value * 1_000_000
    }

    #[test]
    fn 设备丢失错误码归为可恢复() {
        for code in [
            HR_DEVICE_REMOVED,
            HR_DEVICE_RESET,
            HR_DEVICE_HUNG,
            HR_RECREATE_TARGET,
        ] {
            assert_eq!(
                classify_device_fault(code),
                DeviceFault::Recoverable,
                "{code:#x}"
            );
        }
    }

    #[test]
    fn 其它错误码归为致命() {
        for code in [0x8007_0005u32 as i32, 0x8000_4005u32 as i32, -1] {
            assert_eq!(classify_device_fault(code), DeviceFault::Fatal, "{code:#x}");
        }
    }

    #[test]
    fn 呈现结果按错误码分类() {
        // 成功码（含 DXGI_STATUS_OCCLUDED）都算已提交。
        assert_eq!(classify_present_code(0), PresentOutcome::Presented);
        assert_eq!(
            classify_present_code(0x087A_0001),
            PresentOutcome::Presented
        );
        // 本帧未提交：不算失败，下一帧再试。
        assert_eq!(
            classify_present_code(HR_WAS_STILL_DRAWING),
            PresentOutcome::Retry
        );
        // 设备丢失走重建。
        for code in [
            HR_DEVICE_REMOVED,
            HR_DEVICE_RESET,
            HR_DEVICE_HUNG,
            HR_RECREATE_TARGET,
        ] {
            assert_eq!(
                classify_present_code(code),
                PresentOutcome::Recoverable,
                "{code:#x}"
            );
        }
        // 其它失败按现有逻辑退 GDI。
        assert_eq!(
            classify_present_code(0x8007_0005u32 as i32),
            PresentOutcome::Fatal
        );
    }

    #[test]
    fn 重建尝试次数超限后耗尽() {
        let mut limiter = RebuildLimiter::with_limits(
            Duration::from_secs(30),
            3,
            5,
            Duration::from_millis(100),
            Duration::from_secs(1),
        );
        let mut now = 0;
        for _ in 0..3 {
            assert_eq!(limiter.decide(now), RebuildDecision::Attempt);
            limiter.begin_attempt(now);
            limiter.record_success();
            now += ms(1000);
        }
        assert_eq!(limiter.decide(now), RebuildDecision::Exhausted);
        // 窗口滑过 30 秒后额度恢复。
        assert_eq!(limiter.decide(now + ms(30_000)), RebuildDecision::Attempt);
    }

    #[test]
    fn 连续重建失败有退避且最终耗尽() {
        let mut limiter = RebuildLimiter::with_limits(
            Duration::from_secs(30),
            10,
            2,
            Duration::from_millis(400),
            Duration::from_secs(4),
        );
        assert_eq!(limiter.decide(0), RebuildDecision::Attempt);
        limiter.begin_attempt(0);
        limiter.record_failure(0);
        // 还没到首次退避（400ms）之前不再尝试。
        assert_eq!(limiter.decide(ms(399)), RebuildDecision::Backoff);
        // 退避结束后可以再试一次。
        assert_eq!(limiter.decide(ms(400)), RebuildDecision::Attempt);
        limiter.begin_attempt(ms(400));
        limiter.record_failure(ms(400));
        // 连续失败达到 2 次：耗尽，退回 GDI。
        assert_eq!(limiter.decide(ms(5000)), RebuildDecision::Exhausted);
        assert_eq!(limiter.failures(), 2);
    }

    #[test]
    fn 退避随连续失败次数增长并封顶() {
        let mut limiter = RebuildLimiter::with_limits(
            Duration::from_secs(30),
            10,
            6,
            Duration::from_millis(400),
            Duration::from_millis(1000),
        );
        let mut now = 0;
        limiter.begin_attempt(now);
        limiter.record_failure(now);
        now += ms(400);
        assert_eq!(limiter.decide(now), RebuildDecision::Attempt);
        limiter.begin_attempt(now);
        limiter.record_failure(now);
        // 第二次失败后等 800ms。
        assert_eq!(limiter.decide(now + ms(799)), RebuildDecision::Backoff);
        now += ms(800);
        assert_eq!(limiter.decide(now), RebuildDecision::Attempt);
        limiter.begin_attempt(now);
        limiter.record_failure(now);
        // 第三次按 1600ms 算但封顶到 1000ms。
        assert_eq!(limiter.decide(now + ms(999)), RebuildDecision::Backoff);
        assert_eq!(limiter.decide(now + ms(1000)), RebuildDecision::Attempt);
    }

    #[test]
    fn 重建成功清零失败但保留窗口内次数() {
        let mut limiter = RebuildLimiter::with_limits(
            Duration::from_secs(30),
            2,
            3,
            Duration::from_nanos(ms(100)),
            Duration::from_nanos(ms(400)),
        );
        limiter.begin_attempt(0);
        limiter.record_failure(0);
        assert_eq!(limiter.failures(), 1);
        limiter.record_success();
        assert_eq!(limiter.failures(), 0);
        assert_eq!(limiter.decide(ms(1)), RebuildDecision::Attempt);
        limiter.begin_attempt(ms(1));
        limiter.record_success();
        // 窗口内已经尝试 2 次：耗尽，即使没有失败。
        assert_eq!(limiter.decide(ms(2)), RebuildDecision::Exhausted);
    }

    #[test]
    fn 动画判据区分时间驱动与终态帧() {
        assert!(!animation_running(false, false));
        assert!(animation_running(true, false));
        assert!(animation_running(false, true));
        assert!(animation_running(true, true));
    }

    #[test]
    fn 静止画面跳过绘制而动画与重试优先() {
        assert_eq!(frame_action(FrameActivity::default()), FrameAction::Skip);
        // 内容变化：画。
        assert_eq!(
            frame_action(FrameActivity {
                content_changed: true,
                ..FrameActivity::default()
            }),
            FrameAction::Draw
        );
        // 动画在跑：画。
        assert_eq!(
            frame_action(FrameActivity {
                animating: true,
                ..FrameActivity::default()
            }),
            FrameAction::Draw
        );
        // 上一帧没提交：重试优先于其它。
        assert_eq!(
            frame_action(FrameActivity {
                content_changed: true,
                animating: true,
                present_deferred: true,
            }),
            FrameAction::Retry
        );
    }
}
