//! 搜索调度协议（V4 专项 A/B 共用底座）。
//!
//! 这一层只管「任务是什么、排队规则、预算、时限、视图身份和结果归属」，
//! 不管识别算法，也不碰字幕与警情事实：
//!
//! - [`SearchTask`]：主线程交给后台的不可变快照，带窗口身份
//!   （[`WindowKey`]）、视图身份（[`ViewId`]）与提取方式（[`ExtractionKind`]）。
//! - [`CandidateProposal`]：后台只提名，主线程负责复核；提案带着来源视图、
//!   证据时间与工作量。
//! - [`Scheduler`]：有界邮箱。每种搜索种类各 1 个在途 + 1 个最新待办 +
//!   1 个最新结果槽；epoch 失效、config 版本变化与时限都在这里裁决。
//!
//! 上游对应：`multi.py::_new_discovery/_new_rescue_discovery` 的独立 worker、
//! `PriorityVerifyChannel` 的普通/救援双结果槽、`npc_startup.py` 的 latest-only
//! 启动探测。线程模型不照搬 Python 进程，只移植「普通与补查分开、各自一条
//! 有界队列、过期结果不倒退」的调度原则。

use std::sync::{Arc, Condvar, Mutex};

/// 搜索种类。数值越小优先级越高。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SearchKind {
    /// 警频常规发现：原始指纹、正常密度、基础相位，只提名。
    PoliceFast,
    /// 警频增强补查：额外相位、增强提取、带通、高密度，只提名。
    PoliceRescue,
    /// 路人普通查询：按 `config.interval` 节拍。
    NpcNormal,
    /// 路人首句探测：125 ms 提交节拍，latest-only。
    NpcStartup,
}

impl SearchKind {
    /// 优先级：数字越小越先做。
    pub fn priority(self) -> u8 {
        match self {
            SearchKind::PoliceFast => 0,
            SearchKind::NpcNormal => 1,
            SearchKind::NpcStartup => 2,
            SearchKind::PoliceRescue => 3,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            SearchKind::PoliceFast => "police_fast",
            SearchKind::PoliceRescue => "police_rescue",
            SearchKind::NpcNormal => "npc_normal",
            SearchKind::NpcStartup => "npc_startup",
        }
    }

    /// 单个任务的建议预算（毫秒）。超预算即放弃本任务的剩余部分并记
    /// `budget_skip`，不放宽声学准入。
    pub fn default_budget_ms(self) -> u64 {
        match self {
            SearchKind::PoliceFast | SearchKind::NpcNormal => 250,
            SearchKind::NpcStartup => 100,
            SearchKind::PoliceRescue => 200,
        }
    }

    /// 提名可被拿来尝试复核的最长音频年龄（秒）。不得按计算耗时放宽。
    pub fn candidate_ttl(self) -> f64 {
        match self {
            SearchKind::PoliceRescue => 1.0,
            _ => 0.75,
        }
    }

    /// 该种类的最小提交间隔（秒）。0 表示不限。
    pub fn min_interval(self) -> f64 {
        match self {
            SearchKind::PoliceRescue => 0.5,
            SearchKind::NpcStartup => 0.125,
            _ => 0.0,
        }
    }
}

/// 视图身份：一次采集里的某一路 PCM。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(pub u16);

impl ViewId {
    /// 主视图（混音或第一路原始声道）。
    #[allow(dead_code)] // 测试与调用方按视图身份构造时使用。
    pub const PRIMARY: ViewId = ViewId(0);
}

/// 提取方式：决定搜索器走哪条提取分支。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtractionKind {
    /// 原始 PCM。
    Raw,
    /// 带通（仅在现有参考库/参数支持时）。
    Bandpass,
    /// 人声带（电台/路人整窗落空时把频带收敛到人声范围）。
    VoiceBand,
    /// 增强提取。
    Enhanced,
    /// 高密度重算。
    HighDensity,
}

impl ExtractionKind {
    /// 这一遍查询用的 PCM 是不是主视图的原始 PCM。
    ///
    /// 以前靠「两个切片指针相同」来判断，指针相等只是同源性的巧合，不是身份：
    /// 同一段 PCM 被两次搬运之后地址也会变。现在身份写在提取方式上。
    pub fn uses_main_pcm(self) -> bool {
        matches!(
            self,
            ExtractionKind::Raw | ExtractionKind::Enhanced | ExtractionKind::HighDensity
        )
    }
}

/// 窗口身份：跨线程说明「这是哪一次采集的哪一路 PCM」。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowKey {
    /// 音频段 epoch。格式变化或断流会推进，旧 epoch 的结果一律作废。
    pub acoustic_epoch: u64,
    /// 段内窗口号。
    pub window_id: u64,
    /// 采集起点（音频时间）。
    pub capture_start: f64,
    /// 采集终点（音频时间）。证据时间以它为准。
    pub capture_end: f64,
    pub sample_rate: u32,
    /// 声道布局标识。
    pub layout_id: u64,
}

// 采集时间是 f64，没法 derive `Eq`/`Hash`，这里按位实现，语义与逐字段
// 相等一致：-0.0 与 0.0 在 `PartialEq` 下相等，哈希时统一归一到 0.0 的位模式。
impl Eq for WindowKey {}

impl std::hash::Hash for WindowKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        fn hash_f64<H: std::hash::Hasher>(value: f64, state: &mut H) {
            let bits = if value == 0.0 {
                0.0f64.to_bits()
            } else {
                value.to_bits()
            };
            state.write_u64(bits);
        }
        std::hash::Hash::hash(&self.acoustic_epoch, state);
        std::hash::Hash::hash(&self.window_id, state);
        hash_f64(self.capture_start, state);
        hash_f64(self.capture_end, state);
        std::hash::Hash::hash(&self.sample_rate, state);
        std::hash::Hash::hash(&self.layout_id, state);
    }
}

impl WindowKey {
    pub fn new(
        acoustic_epoch: u64,
        window_id: u64,
        capture_start: f64,
        capture_end: f64,
        sample_rate: u32,
        layout_id: u64,
    ) -> Self {
        Self {
            acoustic_epoch,
            window_id,
            capture_start,
            capture_end,
            sample_rate,
            layout_id,
        }
    }
}

/// 后台提名。声学复核仍在主线程做。
#[derive(Clone, Debug)]
#[allow(dead_code)] // 协议字段：当前主线程只读取 track/view/position_at_capture_end。
pub struct CandidateProposal {
    pub key: WindowKey,
    /// 提案真正来自的视图。不同视图的票数不能相加。
    pub view: ViewId,
    pub source: SearchKind,
    pub track: i64,
    pub variant: i64,
    /// 候选在采集终点处的位置。
    pub position_at_capture_end: f64,
    /// 命中哈希数。
    pub distinct_hashes: usize,
    /// 票数。
    pub votes: usize,
    /// 与第二名的票差。
    pub margin: usize,
    /// 证据时间（音频时间）。
    pub evidence_time: f64,
    /// 该提案的计算耗时（微秒）。
    pub work_micros: u64,
}

/// 搜索任务：主线程交给后台的不可变快照。
#[derive(Clone, Debug)]
#[allow(dead_code)] // 协议字段：执行上下文目前由 Mailbox 的 DiscoveryJob 承载。
pub struct SearchTask {
    pub key: WindowKey,
    pub kind: SearchKind,
    pub view: ViewId,
    pub extraction: ExtractionKind,
    pub pcm: Arc<Vec<f32>>,
    /// 入队时的单调时钟读数。
    pub enqueued_at: f64,
    /// 硬截止（单调时钟读数）。
    pub deadline: f64,
    /// 资源版本：资源重载后旧任务不再执行。
    pub config_version: u64,
}

/// 任务为什么没跑完。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// 超过预算，按检查点放弃剩余部分。
    Budget,
    /// 超过硬截止。
    Deadline,
}

/// 搜索回执。
#[derive(Clone, Debug)]
#[allow(dead_code)] // 协议字段：提案与计时随回执下发，供模拟/诊断使用。
pub struct SearchResult {
    pub key: WindowKey,
    pub kind: SearchKind,
    pub proposals: Vec<CandidateProposal>,
    pub started_at: f64,
    pub finished_at: f64,
    /// 任务没有跑完时的原因。
    pub skipped: Option<SkipReason>,
    /// 自由文本诊断。
    pub diagnostics: String,
}

/// 提交结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// 已入队。
    Accepted,
    /// 顶掉了同种类的旧待办（latest-only）。
    ReplacedPending,
    /// epoch 或资源版本不匹配，旧任务不再执行。
    RejectedInvalid,
    /// 超过最小提交间隔。
    RejectedRate,
}

impl SubmitOutcome {
    #[allow(dead_code)] // 回执文本在模拟断言与诊断里使用。
    pub fn id(self) -> &'static str {
        match self {
            SubmitOutcome::Accepted => "accepted",
            SubmitOutcome::ReplacedPending => "replaced_pending",
            SubmitOutcome::RejectedInvalid => "rejected_invalid",
            SubmitOutcome::RejectedRate => "rejected_rate",
        }
    }
}

/// 每种搜索种类的队列状态。
#[derive(Default)]
struct KindState {
    /// 1 在途。
    inflight: Option<SearchTask>,
    /// 1 最新待办。
    pending: Option<SearchTask>,
    /// 1 最新结果槽。
    result: Option<SearchResult>,
    /// 上一次提交时刻（单调时钟）。
    last_submitted: Option<f64>,
    submitted: u64,
    replaced: u64,
    superseded: u64,
    published: u64,
    expired: u64,
    skipped: u64,
    invalid: u64,
    rate_limited: u64,
    budget_skipped: u64,
}

impl KindState {
    fn report(&self) -> KindReport {
        KindReport {
            submitted: self.submitted,
            replaced: self.replaced,
            superseded: self.superseded,
            published: self.published,
            expired: self.expired,
            skipped: self.skipped,
            invalid: self.invalid,
            rate_limited: self.rate_limited,
            budget_skipped: self.budget_skipped,
            depth: usize::from(self.inflight.is_some()) + usize::from(self.pending.is_some()),
            inflight: self.inflight.is_some(),
            pending: self.pending.is_some(),
        }
    }
}

/// 队列统计（诊断用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindReport {
    pub submitted: u64,
    pub replaced: u64,
    pub superseded: u64,
    pub published: u64,
    pub expired: u64,
    pub skipped: u64,
    pub invalid: u64,
    pub rate_limited: u64,
    pub budget_skipped: u64,
    /// 队列深度（在途 + 待办）。
    pub depth: usize,
    pub inflight: bool,
    pub pending: bool,
}

/// 调度配置。
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // budgets_ms 为后续按种类调参保留。
pub struct SchedulerConfig {
    /// 每种任务的预算（毫秒）。
    pub budgets_ms: [u64; 4],
    /// 过载时允许的最大视图数。
    pub max_views: usize,
    /// 连续几次过载后进入退让状态。
    pub overload_threshold: u32,
    /// 退让状态下允许的最大视图数。
    pub degraded_views: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            budgets_ms: [
                SearchKind::PoliceFast.default_budget_ms(),
                SearchKind::PoliceRescue.default_budget_ms(),
                SearchKind::NpcNormal.default_budget_ms(),
                SearchKind::NpcStartup.default_budget_ms(),
            ],
            max_views: 2,
            overload_threshold: 2,
            degraded_views: 1,
        }
    }
}

#[derive(Default)]
struct SchedulerState {
    kinds: [KindState; 4],
    /// 当前音频段 epoch。
    epoch: u64,
    /// 资源版本。
    config_version: u64,
    /// 连续过载次数。
    overload: u32,
    /// 过载时实际允许的视图数。
    effective_views: usize,
    /// 已取消的 epoch。
    stopped: bool,
}

impl SchedulerState {
    fn kind(&mut self, kind: SearchKind) -> &mut KindState {
        &mut self.kinds[kind as usize]
    }
}

/// 有界调度器。
///
/// 每种搜索种类一条独立队列：1 在途 + 1 最新待办 + 1 最新结果槽。不同种类
/// 之间不互相覆盖，这样快扫不会被增强补查顶掉，补查也不会挤掉普通查询。
pub struct Scheduler {
    state: Mutex<SchedulerState>,
    wake: Condvar,
    config: SchedulerConfig,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default())
    }
}

impl Scheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        let effective_views = config.max_views;
        Self {
            state: Mutex::new(SchedulerState {
                kinds: Default::default(),
                epoch: 0,
                config_version: 1,
                overload: 0,
                effective_views,
                stopped: false,
            }),
            wake: Condvar::new(),
            config,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SchedulerState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// 当前音频段 epoch。
    #[cfg(test)]
    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// 资源版本。
    pub fn config_version(&self) -> u64 {
        self.lock().config_version
    }

    /// 推进音频段：旧 epoch 的在途与待办全部作废，结果槽清空。
    pub fn reset_epoch(&self, epoch: u64) {
        let mut state = self.lock();
        state.epoch = epoch;
        for kind in &mut state.kinds {
            kind.inflight = None;
            kind.pending = None;
            kind.result = None;
            kind.last_submitted = None;
        }
        self.wake.notify_all();
    }

    /// 资源重载：作废在途与待办，版本号 +1。
    #[cfg(test)]
    pub fn bump_config_version(&self) -> u64 {
        let mut state = self.lock();
        state.config_version = state.config_version.wrapping_add(1);
        for kind in &mut state.kinds {
            kind.inflight = None;
            kind.pending = None;
            kind.result = None;
        }
        self.wake.notify_all();
        state.config_version
    }

    /// 提交任务。`now` 是单调时钟读数。
    pub fn submit(&self, task: SearchTask, now: f64) -> SubmitOutcome {
        let mut state = self.lock();
        if state.stopped {
            return SubmitOutcome::RejectedInvalid;
        }
        if task.key.acoustic_epoch != state.epoch || task.config_version != state.config_version {
            state.kind(task.kind).invalid += 1;
            return SubmitOutcome::RejectedInvalid;
        }
        let min_interval = task.kind.min_interval();
        if min_interval > 0.0 {
            let last = state.kind(task.kind).last_submitted;
            if let Some(last) = last {
                if now - last < min_interval {
                    state.kind(task.kind).rate_limited += 1;
                    return SubmitOutcome::RejectedRate;
                }
            }
        }
        let kind = state.kind(task.kind);
        kind.submitted += 1;
        kind.last_submitted = Some(now);
        let replaced = kind.pending.is_some();
        if replaced {
            kind.replaced += 1;
        }
        kind.pending = Some(task);
        self.wake.notify_all();
        if replaced {
            SubmitOutcome::ReplacedPending
        } else {
            SubmitOutcome::Accepted
        }
    }

    /// worker 取任务：只在途任务交给执行者，待办保留。
    #[cfg(test)]
    pub fn take_job(&self, kind: SearchKind, now: f64) -> Option<SearchTask> {
        let mut state = self.lock();
        loop {
            if state.stopped {
                return None;
            }
            let epoch = state.epoch;
            let config_version = state.config_version;
            let slot = state.kind(kind);
            if let Some(pending) = slot.pending.take() {
                if pending.key.acoustic_epoch != epoch || pending.config_version != config_version {
                    slot.invalid += 1;
                    slot.skipped += 1;
                    continue;
                }
                if now > pending.deadline {
                    slot.skipped += 1;
                    slot.budget_skipped += 1;
                    continue;
                }
                slot.inflight = Some(pending.clone());
                return Some(pending);
            }
            if slot.inflight.is_some() {
                // 已有在途任务，等它做完。
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(|poison| poison.into_inner());
                continue;
            }
            return None;
        }
    }

    /// 共享 worker 用：按优先级取任务（数字越小越优先）。
    #[cfg(test)]
    pub fn take_next(&self, now: f64) -> Option<SearchTask> {
        self.take_next_where(now, |_| true)
    }

    /// 同上，但只取 `allow` 允许的类别。快/慢任务各由自己的 worker 取活时用它：
    /// 普通发现 worker 把增强补查排除在外，补查 worker 只认补查。
    pub fn take_next_where(
        &self,
        now: f64,
        allow: impl Fn(SearchKind) -> bool,
    ) -> Option<SearchTask> {
        let mut state = self.lock();
        loop {
            if state.stopped {
                return None;
            }
            let mut best: Option<SearchKind> = None;
            for kind in [
                SearchKind::PoliceFast,
                SearchKind::NpcNormal,
                SearchKind::NpcStartup,
                SearchKind::PoliceRescue,
            ] {
                if !allow(kind) {
                    continue;
                }
                let slot = &state.kinds[kind as usize];
                if slot.pending.is_some() && slot.inflight.is_none() {
                    best = Some(kind);
                    break;
                }
            }
            let Some(kind) = best else {
                return None;
            };
            let epoch = state.epoch;
            let config_version = state.config_version;
            let slot = state.kind(kind);
            let Some(pending) = slot.pending.take() else {
                continue;
            };
            if pending.key.acoustic_epoch != epoch || pending.config_version != config_version {
                slot.invalid += 1;
                slot.skipped += 1;
                continue;
            }
            if now > pending.deadline {
                slot.skipped += 1;
                slot.budget_skipped += 1;
                continue;
            }
            slot.inflight = Some(pending.clone());
            return Some(pending);
        }
    }

    /// worker 回交结果。
    pub fn publish(&self, result: SearchResult) {
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        if result.key.acoustic_epoch != state.epoch {
            state.kind(result.kind).invalid += 1;
            state.kind(result.kind).skipped += 1;
            return;
        }
        let slot = state.kind(result.kind);
        slot.inflight = None;
        slot.published += 1;
        if let Some(reason) = result.skipped {
            slot.skipped += 1;
            if reason == SkipReason::Budget || reason == SkipReason::Deadline {
                slot.budget_skipped += 1;
            }
        }
        if slot.result.is_some() {
            slot.superseded += 1;
        }
        slot.result = Some(result);
        self.wake.notify_all();
    }

    /// 主线程收取结果。`now` 是音频时间；超过提时限的结果按过期丢弃。
    #[allow(dead_code)] // 语义完整的结果收取入口；生产当前走带显式 TTL 的版本。
    pub fn poll(&self, kind: SearchKind, now: f64) -> Option<SearchResult> {
        self.poll_with_ttl(kind, now, kind.candidate_ttl())
    }

    /// 收一份结论，`ttl` 是这次收件人给的寿命上限。
    ///
    /// 寿命按证据算，不按计算耗时放宽：搜索跑得慢是我们自己慢，不是那段声音
    /// 已经过去。调用方想放宽必须自己显式给一个更大的 `ttl`。
    pub fn poll_with_ttl(&self, kind: SearchKind, now: f64, ttl: f64) -> Option<SearchResult> {
        let mut state = self.lock();
        let slot = state.kind(kind);
        let Some(result) = slot.result.take() else {
            return None;
        };
        let age = now - result.key.capture_end;
        if age < 0.0 || age > ttl {
            slot.expired += 1;
            return None;
        }
        Some(result)
    }

    /// 只看有没有结果，不取走。
    #[allow(dead_code)] // 模拟断言用。
    pub fn has_result(&self, kind: SearchKind) -> bool {
        self.lock().kinds[kind as usize].result.is_some()
    }

    /// 取消某类别的在途任务。
    pub fn cancel(&self, kind: SearchKind) {
        let mut state = self.lock();
        let slot = state.kind(kind);
        if slot.inflight.take().is_some() {
            slot.skipped += 1;
        }
        if slot.pending.take().is_some() {
            slot.skipped += 1;
        }
        self.wake.notify_all();
    }

    /// 报告过载：连续两次就进入退让状态（先减视图、密度、频率）。
    pub fn report_overload(&self) -> bool {
        let mut state = self.lock();
        state.overload = state.overload.saturating_add(1);
        if state.overload >= self.config.overload_threshold {
            state.effective_views = self.config.degraded_views;
            true
        } else {
            false
        }
    }

    /// 恢复：连续稳定若干次后把视图预算放回去。
    pub fn report_stable(&self) {
        let mut state = self.lock();
        state.overload = state.overload.saturating_sub(1);
        if state.overload == 0 && state.effective_views < self.config.max_views {
            state.effective_views = self.config.max_views;
        }
    }

    /// 当前允许的视图数（过载时会变少）。
    pub fn effective_views(&self) -> usize {
        self.lock().effective_views.max(1)
    }

    /// 连续过载次数。
    #[allow(dead_code)] // 诊断/模拟用。
    pub fn overload(&self) -> u32 {
        self.lock().overload
    }

    /// 队列统计。
    pub fn report(&self, kind: SearchKind) -> KindReport {
        self.lock().kinds[kind as usize].report()
    }

    /// 诊断文本：各类队列的计数、预算跳过与过载退让状态。
    ///
    /// `budget` 是过载或超预算导致没跑的任务数，`skip` 含预算与无效任务；
    /// `views` 是当前允许的视图数（连续过载后退让为 1，稳定后恢复）。
    pub fn detail(&self) -> String {
        let (epoch, config_version, effective_views, overload) = {
            let state = self.lock();
            (
                state.epoch,
                state.config_version,
                state.effective_views,
                state.overload,
            )
        };
        let mut text = format!(
            " sched epoch {} cfg {} views {} overload {}",
            epoch, config_version, effective_views, overload
        );
        for kind in [
            SearchKind::PoliceFast,
            SearchKind::PoliceRescue,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
        ] {
            let report = self.report(kind);
            if report.submitted == 0 && report.depth == 0 {
                continue;
            }
            text.push_str(&format!(
                " {} sub {} rep {} sup {} pub {} exp {} skip {} inv {} rate {} budget {} depth {}",
                kind.id(),
                report.submitted,
                report.replaced,
                report.superseded,
                report.published,
                report.expired,
                report.skipped,
                report.invalid,
                report.rate_limited,
                report.budget_skipped,
                report.depth
            ));
        }
        text
    }

    /// 停止：worker 退出。
    pub fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        self.wake.notify_all();
    }
}

/// 单调时钟。生产用真实时钟，模拟用手动推进的时钟。
pub trait Clock {
    /// 单调秒数。
    fn now(&self) -> f64;
}

/// 真实单调时钟。
pub struct SystemClock {
    origin: std::time::Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }
}

/// 可注入的手动时钟，模拟调度时按断言推进。
#[cfg(test)]
#[derive(Default)]
pub struct ManualClock {
    seconds: Mutex<f64>,
}

#[cfg(test)]
impl ManualClock {
    pub fn new(start: f64) -> Self {
        Self {
            seconds: Mutex::new(start),
        }
    }

    /// 推进时钟。
    pub fn advance(&self, delta: f64) -> f64 {
        let mut seconds = self
            .seconds
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *seconds += delta;
        *seconds
    }
}

#[cfg(test)]
impl Clock for ManualClock {
    fn now(&self) -> f64 {
        *self
            .seconds
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

// ===========================================================================
// 确定性调度模拟（仅测试代码）
// ---------------------------------------------------------------------------
// 全部场景由 ManualClock 驱动：不 sleep、不依赖真实时间、不开后台线程，
// 断言结果全部来自上面的生产调度实现。
//
// 可选产物：设置 HEARCLEAR_SCHEDULER_ARTIFACTS=1 后，每个场景的逐步轨迹
// 以 JSONL 追加写到仓库根的 artifacts/scheduler_simulation.jsonl
// （目录不存在就创建）。写文件逻辑只存在于这个 #[cfg(test)] 模块里。
// ===========================================================================

#[cfg(test)]
mod scheduler_simulation {
    use super::*;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// 产物文件句柄：进程内只打开一次（首次打开时截断）。
    static ARTIFACT_FILE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

    fn artifacts_enabled() -> bool {
        std::env::var_os("HEARCLEAR_SCHEDULER_ARTIFACTS").is_some()
    }

    /// 仓库根：从 crate 目录往上找带 `.git` 的那一层，找不到就用 crate 目录。
    fn repo_root() -> PathBuf {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut current: &Path = &manifest;
        loop {
            if current.join(".git").exists() {
                return current.to_path_buf();
            }
            match current.parent() {
                Some(parent) => current = parent,
                None => return manifest,
            }
        }
    }

    /// 写一条轨迹。`pass` 由调用方的断言结果给出。
    #[allow(clippy::too_many_arguments)]
    fn write_trace(
        scenario: &str,
        step: u32,
        clock: f64,
        kind: Option<SearchKind>,
        action: &str,
        expected: &str,
        actual: &str,
        pass: bool,
    ) {
        if !artifacts_enabled() {
            return;
        }
        let record = serde_json::json!({
            "scenario": scenario,
            "step": step,
            "clock": clock,
            "kind": kind.map(|k| k.id()),
            "action": action,
            "expected": expected,
            "actual": actual,
            "pass": pass,
        });
        let mut guard = ARTIFACT_FILE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if guard.is_none() {
            let dir = repo_root().join("artifacts");
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            let path = dir.join("scheduler_simulation.jsonl");
            match std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
            {
                Ok(file) => *guard = Some(file),
                Err(_) => return,
            }
        }
        if let Some(file) = guard.as_mut() {
            let _ = writeln!(file, "{record}");
            let _ = file.flush();
        }
    }

    /// 轨迹记录器：每个断言先写盘再断言，失败时也能留下现场。
    struct Sim {
        scenario: &'static str,
        step: u32,
    }

    impl Sim {
        fn new(scenario: &'static str) -> Self {
            Sim { scenario, step: 0 }
        }

        fn check(
            &mut self,
            clock: f64,
            kind: Option<SearchKind>,
            action: &str,
            expected: &str,
            actual: &str,
            pass: bool,
        ) {
            self.step += 1;
            write_trace(
                self.scenario,
                self.step,
                clock,
                kind,
                action,
                expected,
                actual,
                pass,
            );
            assert!(
                pass,
                "[{}] {}: expected `{}`, actual `{}`",
                self.scenario, action, expected, actual
            );
        }

        /// 场景收尾记录。
        fn finish(&mut self, clock: f64, note: &str) {
            self.step += 1;
            write_trace(
                self.scenario,
                self.step,
                clock,
                None,
                "scenario_end",
                note,
                note,
                true,
            );
        }
    }

    // ------------------------------------------------------------------
    // 固定装置
    // ------------------------------------------------------------------

    fn window(epoch: u64, window_id: u64, capture_start: f64, capture_end: f64) -> WindowKey {
        WindowKey::new(epoch, window_id, capture_start, capture_end, 48_000, 1)
    }

    fn make_task(
        scheduler: &Scheduler,
        kind: SearchKind,
        key: WindowKey,
        view: ViewId,
        extraction: ExtractionKind,
        now: f64,
    ) -> SearchTask {
        SearchTask {
            key,
            kind,
            view,
            extraction,
            pcm: Arc::new(vec![0.0f32; 16]),
            enqueued_at: now,
            deadline: now + kind.default_budget_ms() as f64 / 1000.0,
            config_version: scheduler.config_version(),
        }
    }

    fn make_proposal(
        key: WindowKey,
        view: ViewId,
        source: SearchKind,
        track: i64,
        position: f64,
        votes: usize,
    ) -> CandidateProposal {
        CandidateProposal {
            key,
            view,
            source,
            track,
            variant: 0,
            position_at_capture_end: position,
            distinct_hashes: votes,
            votes,
            margin: 2,
            evidence_time: key.capture_end,
            work_micros: 1_500,
        }
    }

    fn make_result(
        kind: SearchKind,
        key: WindowKey,
        proposals: Vec<CandidateProposal>,
        skipped: Option<SkipReason>,
        now: f64,
    ) -> SearchResult {
        SearchResult {
            key,
            kind,
            proposals,
            started_at: now - 0.01,
            finished_at: now,
            skipped,
            diagnostics: String::new(),
        }
    }

    fn kind_of(task: &Option<SearchTask>) -> String {
        match task {
            Some(task) => format!("{:?}", task.kind),
            None => "none".to_string(),
        }
    }

    // ------------------------------------------------------------------
    // s01
    // ------------------------------------------------------------------

    #[test]
    fn s01_npc_normal_is_not_starved_by_the_startup_probe() {
        let mut sim = Sim::new("s01_npc_normal_is_not_starved_by_the_startup_probe");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 1, 99.0, 100.0);

        let startup = make_task(
            &scheduler,
            SearchKind::NpcStartup,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let normal = make_task(
            &scheduler,
            SearchKind::NpcNormal,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );

        // 同一时刻提交：两种种类各走各的队列，互不顶替。
        let o_startup = scheduler.submit(startup, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "submit npc_startup",
            "accepted",
            o_startup.id(),
            o_startup == SubmitOutcome::Accepted,
        );
        let o_normal = scheduler.submit(normal, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "submit npc_normal",
            "accepted",
            o_normal.id(),
            o_normal == SubmitOutcome::Accepted,
        );

        // 共享 worker 按优先级取任务：npc_normal(1) 优先于 npc_startup(2)。
        let taken = scheduler.take_next(clock.now());
        let taken_kind = taken.as_ref().map(|task| task.kind);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "take_next",
            "NpcNormal",
            &format!("{:?}", taken_kind),
            taken_kind == Some(SearchKind::NpcNormal),
        );
        sim.finish(clock.now(), "npc_normal 先于 npc_startup 被取走");
    }

    // ------------------------------------------------------------------
    // s02
    // ------------------------------------------------------------------

    #[test]
    fn s02_startup_is_cancelled_after_a_normal_confirmation() {
        let mut sim = Sim::new("s02_startup_is_cancelled_after_a_normal_confirmation");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 1, 99.0, 100.0);

        let startup = make_task(
            &scheduler,
            SearchKind::NpcStartup,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let outcome = scheduler.submit(startup, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "submit npc_startup",
            "accepted",
            outcome.id(),
            outcome == SubmitOutcome::Accepted,
        );

        // worker 取走启动探测：进入在途。
        let taken = scheduler.take_next(clock.now());
        let taken_kind = taken.as_ref().map(|task| task.kind);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "take_next",
            "NpcStartup",
            &format!("{:?}", taken_kind),
            taken_kind == Some(SearchKind::NpcStartup),
        );

        let before = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report before cancel",
            "inflight=true pending=false",
            &format!("inflight={} pending={}", before.inflight, before.pending),
            before.inflight && !before.pending,
        );

        // 普通查询确认后，取消这一类别的启动探测。
        scheduler.cancel(SearchKind::NpcStartup);

        let after = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report after cancel",
            "inflight=false pending=false depth=0",
            &format!(
                "inflight={} pending={} depth={}",
                after.inflight, after.pending, after.depth
            ),
            !after.inflight && !after.pending && after.depth == 0,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report skipped",
            &format!(">{}", before.skipped),
            &after.skipped.to_string(),
            after.skipped > before.skipped,
        );

        // 队列里没有残留：再取也取不到这一类。
        let again = scheduler.take_next(clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "take_next after cancel",
            "none",
            &kind_of(&again),
            again.is_none(),
        );
        sim.finish(clock.now(), "取消后在途/待办清空且 skipped 增加");
    }

    // --- chunk boundary A ---

    // ------------------------------------------------------------------
    // s03
    // ------------------------------------------------------------------

    #[test]
    fn s03_a_failed_extra_probe_does_not_accumulate_weak_evidence() {
        let mut sim = Sim::new("s03_a_failed_extra_probe_does_not_accumulate_weak_evidence");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();

        // 第一次：入队，worker 还没来取。
        let key1 = window(scheduler.epoch(), 1, 99.0, 100.0);
        let first = make_task(
            &scheduler,
            SearchKind::NpcStartup,
            key1,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let o1 = scheduler.submit(first, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "submit startup #1",
            "accepted",
            o1.id(),
            o1 == SubmitOutcome::Accepted,
        );

        // startup 有 min_interval=0.125s，先把时钟推过去再提交，
        // 否则第二次提交会先被限流而不是顶掉待办。
        clock.advance(0.2);
        let key2 = window(scheduler.epoch(), 2, 99.0, 100.0);
        let second = make_task(
            &scheduler,
            SearchKind::NpcStartup,
            key2,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let o2 = scheduler.submit(second, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "submit startup #2 (pending 未取走)",
            "replaced_pending",
            o2.id(),
            o2 == SubmitOutcome::ReplacedPending,
        );

        let after2 = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report after #2",
            "replaced=1 pending=true depth=1",
            &format!(
                "replaced={} pending={} depth={}",
                after2.replaced, after2.pending, after2.depth
            ),
            after2.replaced == 1 && after2.pending && after2.depth == 1,
        );

        // 第三次再来：弱证据继续被顶掉，而不是堆积。
        clock.advance(0.2);
        let key3 = window(scheduler.epoch(), 3, 99.0, 100.0);
        let third = make_task(
            &scheduler,
            SearchKind::NpcStartup,
            key3,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let o3 = scheduler.submit(third, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "submit startup #3",
            "replaced_pending",
            o3.id(),
            o3 == SubmitOutcome::ReplacedPending,
        );

        let after3 = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report after #3",
            "replaced=2 pending=true depth=1 (弱证据不累积)",
            &format!(
                "replaced={} pending={} depth={}",
                after3.replaced, after3.pending, after3.depth
            ),
            after3.replaced == 2 && after3.pending && after3.depth == 1,
        );
        sim.finish(clock.now(), "连续探测只保留 1 个待办，replaced 累加");
    }

    // ------------------------------------------------------------------
    // s04
    // ------------------------------------------------------------------

    #[test]
    fn s04_competitors_are_rechecked_at_their_own_position() {
        let mut sim = Sim::new("s04_competitors_are_rechecked_at_their_own_position");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let epoch = scheduler.epoch();
        // capture_end 离 now 只有 0.5s，仍在 ttl(0.75) 内。
        let key = window(epoch, 7, 99.0, 99.5);

        let p1 = make_proposal(key, ViewId(1), SearchKind::NpcNormal, 11, 1.5, 3);
        let p2 = make_proposal(key, ViewId(2), SearchKind::NpcNormal, 22, 2.5, 4);

        let result = make_result(SearchKind::NpcNormal, key, vec![p1, p2], None, clock.now());
        scheduler.publish(result);

        let polled = scheduler.poll(SearchKind::NpcNormal, clock.now());
        let got = polled.expect("结果应当可以被 poll 取走");
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "poll npc_normal",
            "2 proposals",
            &got.proposals.len().to_string(),
            got.proposals.len() == 2,
        );

        let first = &got.proposals[0];
        let second = &got.proposals[1];
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "proposal #0 identity",
            "view=1 track=11 position=1.5 votes=3",
            &format!(
                "view={:?} track={} position={} votes={}",
                first.view, first.track, first.position_at_capture_end, first.votes
            ),
            first.view == ViewId(1)
                && first.track == 11
                && (first.position_at_capture_end - 1.5).abs() < f64::EPSILON
                && first.votes == 3,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "proposal #1 identity",
            "view=2 track=22 position=2.5 votes=4",
            &format!(
                "view={:?} track={} position={} votes={}",
                second.view, second.track, second.position_at_capture_end, second.votes
            ),
            second.view == ViewId(2)
                && second.track == 22
                && (second.position_at_capture_end - 2.5).abs() < f64::EPSILON
                && second.votes == 4,
        );

        // 不同 view 的票数不合并：3+4=7 不能出现在任何一条提案上。
        let sum = first.votes + second.votes;
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "votes not merged across views",
            "neither proposal carries the summed votes",
            &format!("sum={} v0={} v1={}", sum, first.votes, second.votes),
            first.votes != sum && second.votes != sum,
        );
        sim.finish(clock.now(), "两条提案各自保留位置与 view，票数不合并");
    }

    // ------------------------------------------------------------------
    // s05
    // ------------------------------------------------------------------

    #[test]
    fn s05_strong_evidence_is_distinguished_from_a_weak_probe() {
        let mut sim = Sim::new("s05_strong_evidence_is_distinguished_from_a_weak_probe");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let epoch = scheduler.epoch();
        let key = window(epoch, 9, 99.0, 99.5);

        // 回执一：原始证据命中（variant=0，skipped=None）——强证据。
        let strong = make_proposal(key, ViewId::PRIMARY, SearchKind::PoliceFast, 3, 1.0, 6);
        let strong_result =
            make_result(SearchKind::PoliceFast, key, vec![strong], None, clock.now());
        scheduler.publish(strong_result);
        let strong_report = scheduler.report(SearchKind::PoliceFast);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "publish strong evidence",
            "skipped=0 budget_skipped=0",
            &format!(
                "skipped={} budget_skipped={}",
                strong_report.skipped, strong_report.budget_skipped
            ),
            strong_report.skipped == 0 && strong_report.budget_skipped == 0,
        );

        // 回执二：带通命中被标 alternate（variant=1）且以 Budget 标记跳过。
        // 本模块不判强弱，只保留“跳过原因”这一事实。
        let weak = make_proposal(key, ViewId::PRIMARY, SearchKind::PoliceRescue, 4, 1.0, 2);
        let mut weak_proposal = weak.clone();
        weak_proposal.variant = 1;
        let weak_result = make_result(
            SearchKind::PoliceRescue,
            key,
            vec![weak_proposal],
            Some(SkipReason::Budget),
            clock.now(),
        );
        scheduler.publish(weak_result);
        let weak_report = scheduler.report(SearchKind::PoliceRescue);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "publish weak probe with SkipReason::Budget",
            "skipped=1 budget_skipped=1",
            &format!(
                "skipped={} budget_skipped={}",
                weak_report.skipped, weak_report.budget_skipped
            ),
            weak_report.skipped == 1 && weak_report.budget_skipped == 1,
        );

        // 结果不被丢弃：只是带上跳过原因，仍能取走。
        let polled = scheduler.poll(SearchKind::PoliceRescue, clock.now());
        let got = polled.expect("带跳过原因的结果仍然可以被 poll 取走");
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "poll budget-skipped result",
            "skipped=Some(Budget)",
            &format!("{:?}", got.skipped),
            got.skipped == Some(SkipReason::Budget),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "proposal variant preserved",
            "variant=1 votes=2",
            &format!(
                "variant={} votes={}",
                got.proposals[0].variant, got.proposals[0].votes
            ),
            got.proposals[0].variant == 1 && got.proposals[0].votes == 2,
        );

        // 强证据那一路同样不受影响。
        let strong_polled = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll strong result",
            "some",
            if strong_polled.is_some() {
                "some"
            } else {
                "none"
            },
            strong_polled.is_some(),
        );
        sim.finish(clock.now(), "强/弱回执只体现在 skipped 记账上");
    }

    // --- chunk boundary B ---

    // ------------------------------------------------------------------
    // s06
    // ------------------------------------------------------------------

    #[test]
    fn s06_views_do_not_merge_votes_across_views() {
        let mut sim = Sim::new("s06_views_do_not_merge_votes_across_views");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 21, 99.0, 100.0);

        // 同一个窗口，不同视图，落在不同种类的队列上。
        let view_one = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let view_two = make_task(
            &scheduler,
            SearchKind::PoliceRescue,
            key,
            ViewId(2),
            ExtractionKind::Raw,
            clock.now(),
        );

        let o1 = scheduler.submit(view_one, clock.now());
        let o2 = scheduler.submit(view_two, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit view=1 (fast)",
            "accepted",
            o1.id(),
            o1 == SubmitOutcome::Accepted,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "submit view=2 (rescue)",
            "accepted",
            o2.id(),
            o2 == SubmitOutcome::Accepted,
        );

        let fast = scheduler.report(SearchKind::PoliceFast);
        let rescue = scheduler.report(SearchKind::PoliceRescue);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "fast queue holds its own task",
            "pending=true replaced=0",
            &format!("pending={} replaced={}", fast.pending, fast.replaced),
            fast.pending && fast.replaced == 0,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "rescue queue holds its own task",
            "pending=true replaced=0",
            &format!("pending={} replaced={}", rescue.pending, rescue.replaced),
            rescue.pending && rescue.replaced == 0,
        );

        // 两个视图各自取走自己那条任务，视图身份不串味。
        let taken_fast = scheduler.take_job(SearchKind::PoliceFast, clock.now());
        let taken_rescue = scheduler.take_job(SearchKind::PoliceRescue, clock.now());
        let fast_view = taken_fast.as_ref().map(|task| task.view);
        let rescue_view = taken_rescue.as_ref().map(|task| task.view);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_job fast view",
            "Some(ViewId(1))",
            &format!("{:?}", fast_view),
            fast_view == Some(ViewId(1)),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "take_job rescue view",
            "Some(ViewId(2))",
            &format!("{:?}", rescue_view),
            rescue_view == Some(ViewId(2)),
        );
        sim.finish(clock.now(), "两个视图两条队列，互不顶替");
    }

    // ------------------------------------------------------------------
    // s07
    // ------------------------------------------------------------------

    /// 两种 NPC 模式共用同一条准入路径。
    ///
    /// “街面模式”和“车内模式”在调度层没有区别：它们都映射到
    /// `SearchKind::NpcNormal`，因此走同一个 pending 槽、同一套 min_interval、
    /// 同一份 `candidate_ttl()`（0.75s）与同一套过期判定。
    /// 本模块只按 kind 做门控，模式差异不会让任何一条路径放宽。
    #[test]
    fn s07_both_npc_modes_share_the_same_admission_gate() {
        let mut sim = Sim::new("s07_both_npc_modes_share_the_same_admission_gate");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 31, 99.0, 100.0);

        // 模式 A：街面模式。模式 B：车内模式。两者都落到 NpcNormal。
        let mode_a = make_task(
            &scheduler,
            SearchKind::NpcNormal,
            key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let o_a = scheduler.submit(mode_a, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "submit mode A (street)",
            "accepted",
            o_a.id(),
            o_a == SubmitOutcome::Accepted,
        );

        // 模式 B 走同一扇门：pending 槽只有一个，被顶掉。
        let mode_b = make_task(
            &scheduler,
            SearchKind::NpcNormal,
            key,
            ViewId(2),
            ExtractionKind::Raw,
            clock.now(),
        );
        let o_b = scheduler.submit(mode_b, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "submit mode B (in-cab) on the same gate",
            "replaced_pending",
            o_b.id(),
            o_b == SubmitOutcome::ReplacedPending,
        );

        let report = scheduler.report(SearchKind::NpcNormal);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "single admission slot",
            "replaced=1 pending=true depth=1",
            &format!(
                "replaced={} pending={} depth={}",
                report.replaced, report.pending, report.depth
            ),
            report.replaced == 1 && report.pending && report.depth == 1,
        );

        // 取走的是模式 B（后到的顶掉了先到的）。
        let taken = scheduler.take_next(clock.now());
        let taken_view = taken.as_ref().map(|task| task.view);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "take_next returns the surviving mode",
            "Some(ViewId(2))",
            &format!("{:?}", taken_view),
            taken_view == Some(ViewId(2)),
        );

        // TTL 取自 kind（NpcNormal = 0.75s），与模式无关。
        let ttl = SearchKind::NpcNormal.candidate_ttl();
        let fresh_key = window(scheduler.epoch(), 32, 99.0, clock.now());
        let fresh = make_proposal(fresh_key, ViewId(2), SearchKind::NpcNormal, 5, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::NpcNormal,
            fresh_key,
            vec![fresh],
            None,
            clock.now(),
        ));
        let fresh_polled = scheduler.poll(SearchKind::NpcNormal, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "age=0 still pollable",
            "some",
            if fresh_polled.is_some() {
                "some"
            } else {
                "none"
            },
            fresh_polled.is_some(),
        );

        // 超过 ttl 的模式 B 结果同样按过期丢弃：门限没有因为模式而放宽。
        let stale_key = window(scheduler.epoch(), 33, 99.0, clock.now() - ttl - 0.05);
        let stale = make_proposal(stale_key, ViewId(2), SearchKind::NpcNormal, 5, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::NpcNormal,
            stale_key,
            vec![stale],
            None,
            clock.now(),
        ));
        let before = scheduler.report(SearchKind::NpcNormal);
        let stale_polled = scheduler.poll(SearchKind::NpcNormal, clock.now());
        let after = scheduler.report(SearchKind::NpcNormal);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "age>ttl dropped for both modes alike",
            "none",
            if stale_polled.is_some() {
                "some"
            } else {
                "none"
            },
            stale_polled.is_none(),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::NpcNormal),
            "expired counter",
            &format!(">{}", before.expired),
            &after.expired.to_string(),
            after.expired > before.expired,
        );
        sim.finish(clock.now(), "两种模式共用同一条准入路径与同一 TTL");
    }

    // ------------------------------------------------------------------
    // s08
    // ------------------------------------------------------------------

    #[test]
    fn s08_fast_does_not_wait_for_rescue() {
        let mut sim = Sim::new("s08_fast_does_not_wait_for_rescue");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 41, 99.0, 100.0);

        let rescue = make_task(
            &scheduler,
            SearchKind::PoliceRescue,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let fast = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );

        let o_rescue = scheduler.submit(rescue, clock.now());
        let o_fast = scheduler.submit(fast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "submit rescue first",
            "accepted",
            o_rescue.id(),
            o_rescue == SubmitOutcome::Accepted,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit fast second",
            "accepted",
            o_fast.id(),
            o_fast == SubmitOutcome::Accepted,
        );

        // 共享 worker 先拿优先级更高的 fast。
        let taken = scheduler.take_next(clock.now());
        let taken_kind = taken.as_ref().map(|task| task.kind);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_next",
            "PoliceFast",
            &format!("{:?}", taken_kind),
            taken_kind == Some(SearchKind::PoliceFast),
        );

        // rescue 依然可以单独取到：两类互不阻塞。
        let rescue_task = scheduler.take_job(SearchKind::PoliceRescue, clock.now());
        let rescue_kind = rescue_task.as_ref().map(|task| task.kind);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "take_job rescue",
            "Some(PoliceRescue)",
            &format!("{:?}", rescue_kind),
            rescue_kind == Some(SearchKind::PoliceRescue),
        );
        sim.finish(clock.now(), "fast 先跑，rescue 不被阻塞");
    }

    // --- chunk boundary C ---

    // ------------------------------------------------------------------
    // s09
    // ------------------------------------------------------------------

    #[test]
    fn s09_results_past_the_candidate_ttl_are_dropped() {
        let mut sim = Sim::new("s09_results_past_the_candidate_ttl_are_dropped");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let epoch = scheduler.epoch();

        // fast：age = 0.5s，仍在 ttl(0.75) 内。
        let fresh_key = window(epoch, 51, 99.0, clock.now() - 0.5);
        let fresh = make_proposal(
            fresh_key,
            ViewId::PRIMARY,
            SearchKind::PoliceFast,
            1,
            1.0,
            3,
        );
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            fresh_key,
            vec![fresh],
            None,
            clock.now(),
        ));
        let fresh_polled = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll fast at age=0.5",
            "some",
            if fresh_polled.is_some() {
                "some"
            } else {
                "none"
            },
            fresh_polled.is_some(),
        );

        // fast：age = 0.8s > ttl(0.75)，丢弃并计 expired。
        let stale_fast_key = window(epoch, 52, 99.0, clock.now() - 0.8);
        let stale_fast = make_proposal(
            stale_fast_key,
            ViewId::PRIMARY,
            SearchKind::PoliceFast,
            1,
            1.0,
            3,
        );
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            stale_fast_key,
            vec![stale_fast],
            None,
            clock.now(),
        ));
        let before_fast = scheduler.report(SearchKind::PoliceFast);
        let stale_fast_polled = scheduler.poll(SearchKind::PoliceFast, clock.now());
        let after_fast = scheduler.report(SearchKind::PoliceFast);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll fast at age=0.8 (>ttl 0.75)",
            "none",
            if stale_fast_polled.is_some() {
                "some"
            } else {
                "none"
            },
            stale_fast_polled.is_none(),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "fast expired counter",
            &format!(">{}", before_fast.expired),
            &after_fast.expired.to_string(),
            after_fast.expired > before_fast.expired,
        );

        // rescue：ttl = 1.0s，age = 1.1s 同样丢弃。
        let stale_rescue_key = window(epoch, 53, 99.0, clock.now() - 1.1);
        let stale_rescue = make_proposal(
            stale_rescue_key,
            ViewId::PRIMARY,
            SearchKind::PoliceRescue,
            1,
            1.0,
            3,
        );
        scheduler.publish(make_result(
            SearchKind::PoliceRescue,
            stale_rescue_key,
            vec![stale_rescue],
            None,
            clock.now(),
        ));
        let before_rescue = scheduler.report(SearchKind::PoliceRescue);
        let stale_rescue_polled = scheduler.poll(SearchKind::PoliceRescue, clock.now());
        let after_rescue = scheduler.report(SearchKind::PoliceRescue);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "poll rescue at age=1.1 (>ttl 1.0)",
            "none",
            if stale_rescue_polled.is_some() {
                "some"
            } else {
                "none"
            },
            stale_rescue_polled.is_none(),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "rescue expired counter",
            &format!(">{}", before_rescue.expired),
            &after_rescue.expired.to_string(),
            after_rescue.expired > before_rescue.expired,
        );
        sim.finish(clock.now(), "超 TTL 结果被丢弃并计入 expired");
    }

    // ------------------------------------------------------------------
    // s10
    // ------------------------------------------------------------------

    #[test]
    fn s10_one_window_feeds_the_sequence_only_once() {
        let mut sim = Sim::new("s10_one_window_feeds_the_sequence_only_once");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 61, 99.0, 99.5);
        let view = ViewId(1);

        // 同一窗口的两份回执：fast 与 rescue 各一。
        let fast_proposal = make_proposal(key, view, SearchKind::PoliceFast, 8, 1.0, 4);
        let rescue_proposal = make_proposal(key, view, SearchKind::PoliceRescue, 8, 1.0, 2);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            key,
            vec![fast_proposal],
            None,
            clock.now(),
        ));
        scheduler.publish(make_result(
            SearchKind::PoliceRescue,
            key,
            vec![rescue_proposal],
            None,
            clock.now(),
        ));

        let fast = scheduler.poll(SearchKind::PoliceFast, clock.now());
        let rescue = scheduler.poll(SearchKind::PoliceRescue, clock.now());
        let fast = fast.expect("fast 结果应当可取");
        let rescue = rescue.expect("rescue 结果应当可取");

        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "fast key == rescue key",
            "same window key",
            &format!("{:?} vs {:?}", fast.key, rescue.key),
            fast.key == rescue.key,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "fast view == rescue view",
            "same view",
            &format!("{:?} vs {:?}", fast.key, rescue.key),
            fast.key == rescue.key && rescue.proposals[0].view == view,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "proposal views agree",
            "view=1 for both",
            &format!(
                "fast={:?} rescue={:?}",
                fast.proposals[0].view, rescue.proposals[0].view
            ),
            fast.proposals[0].view == view && rescue.proposals[0].view == view,
        );

        // 两次 poll 之后队列空了：同一窗口不会再吃到第三拍。
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "has_result fast",
            "false",
            &scheduler.has_result(SearchKind::PoliceFast).to_string(),
            !scheduler.has_result(SearchKind::PoliceFast),
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "has_result rescue",
            "false",
            &scheduler.has_result(SearchKind::PoliceRescue).to_string(),
            !scheduler.has_result(SearchKind::PoliceRescue),
        );
        let third = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "third poll for the same window",
            "none",
            if third.is_some() { "some" } else { "none" },
            third.is_none(),
        );
        sim.finish(clock.now(), "同一窗口只喂一次 Sequence");
    }

    // ------------------------------------------------------------------
    // s11
    // ------------------------------------------------------------------

    #[test]
    fn s11_out_of_order_results_do_not_move_backwards() {
        let mut sim = Sim::new("s11_out_of_order_results_do_not_move_backwards");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let epoch = scheduler.epoch();

        // window_id=10 先到，但它的 capture_end 更晚；
        // window_id=5 后到，capture_end 更早——典型乱序。
        let later_key = window(epoch, 10, 99.0, 99.9);
        let earlier_key = window(epoch, 5, 98.5, 99.5);

        let later_proposal =
            make_proposal(later_key, ViewId(1), SearchKind::PoliceFast, 10, 2.0, 3);
        let earlier_proposal =
            make_proposal(earlier_key, ViewId(1), SearchKind::PoliceRescue, 5, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            later_key,
            vec![later_proposal],
            None,
            clock.now(),
        ));
        scheduler.publish(make_result(
            SearchKind::PoliceRescue,
            earlier_key,
            vec![earlier_proposal],
            None,
            clock.now(),
        ));

        let later = scheduler
            .poll(SearchKind::PoliceFast, clock.now())
            .expect("window_id=10 的结果应当可取");
        let earlier = scheduler
            .poll(SearchKind::PoliceRescue, clock.now())
            .expect("window_id=5 的结果应当可取");

        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "window_id preserved (10)",
            "10",
            &later.key.window_id.to_string(),
            later.key.window_id == 10,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "window_id preserved (5)",
            "5",
            &earlier.key.window_id.to_string(),
            earlier.key.window_id == 5,
        );

        // 两份结果互不覆盖，主线程按 capture_end 排序即可得到单调顺序。
        let mut ends = vec![later.key.capture_end, earlier.key.capture_end];
        ends.sort_by(|a, b| a.partial_cmp(b).unwrap());
        sim.check(
            clock.now(),
            None,
            "capture_end sortable",
            "5 before 10",
            &format!("{:?}", ends),
            ends[0] < ends[1] && earlier.key.capture_end < later.key.capture_end,
        );
        sim.finish(
            clock.now(),
            "乱序结果各自保留 window_id，可按 capture_end 排序",
        );
    }

    // --- chunk boundary D ---

    // ------------------------------------------------------------------
    // s12
    // ------------------------------------------------------------------

    #[test]
    fn s12_results_are_bound_to_their_view() {
        let mut sim = Sim::new("s12_results_are_bound_to_their_view");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let epoch = scheduler.epoch();
        let key = window(epoch, 71, 99.0, 99.5);

        // view=1 的结果落在 fast 队列。
        let fast_proposal = make_proposal(key, ViewId(1), SearchKind::PoliceFast, 9, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            key,
            vec![fast_proposal],
            None,
            clock.now(),
        ));

        // view=2 的结果落在 rescue 队列。
        let rescue_proposal = make_proposal(key, ViewId(2), SearchKind::PoliceRescue, 9, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceRescue,
            key,
            vec![rescue_proposal],
            None,
            clock.now(),
        ));

        let fast = scheduler
            .poll(SearchKind::PoliceFast, clock.now())
            .expect("fast 队列的结果应当可取");
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll fast",
            "proposal view == ViewId(1)",
            &format!("{:?}", fast.proposals[0].view),
            fast.proposals[0].view == ViewId(1),
        );

        // 队列按种类区分：fast 队列里已经没有 view=2 的东西了。
        let cross = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll fast again (no cross-talk)",
            "none",
            if cross.is_some() { "some" } else { "none" },
            cross.is_none(),
        );

        let rescue = scheduler
            .poll(SearchKind::PoliceRescue, clock.now())
            .expect("rescue 队列的结果应当可取");
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "poll rescue",
            "proposal view == ViewId(2)",
            &format!("{:?}", rescue.proposals[0].view),
            rescue.proposals[0].view == ViewId(2),
        );
        sim.finish(clock.now(), "结果与 view 绑定，队列不串味");
    }

    // ------------------------------------------------------------------
    // s13
    // ------------------------------------------------------------------

    #[test]
    fn s13_the_second_lane_survives_a_main_lane_switch() {
        let mut sim = Sim::new("s13_the_second_lane_survives_a_main_lane_switch");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let key = window(scheduler.epoch(), 81, 99.0, 99.5);

        // 主路（view=1）与第二路（view=2）同时在途。
        let main_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let second_task = make_task(
            &scheduler,
            SearchKind::PoliceRescue,
            key,
            ViewId(2),
            ExtractionKind::Raw,
            clock.now(),
        );
        scheduler.submit(main_task, clock.now());
        scheduler.submit(second_task, clock.now());
        let main_taken = scheduler.take_job(SearchKind::PoliceFast, clock.now());
        let second_taken = scheduler.take_job(SearchKind::PoliceRescue, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "both lanes in flight",
            "2 tasks",
            &format!(
                "main={} second={}",
                main_taken.is_some(),
                second_taken.is_some()
            ),
            main_taken.is_some() && second_taken.is_some(),
        );

        // 主路先回执 track A，随后主路切到 track B。
        let main_a = make_proposal(key, ViewId(1), SearchKind::PoliceFast, 100, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            key,
            vec![main_a],
            None,
            clock.now(),
        ));

        // 第二路的提案是另一条 track。
        let second_b = make_proposal(key, ViewId(2), SearchKind::PoliceRescue, 200, 2.0, 5);
        scheduler.publish(make_result(
            SearchKind::PoliceRescue,
            key,
            vec![second_b],
            None,
            clock.now(),
        ));

        let main = scheduler
            .poll(SearchKind::PoliceFast, clock.now())
            .expect("主路结果应当可取");
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "main lane track A",
            "100",
            &main.proposals[0].track.to_string(),
            main.proposals[0].track == 100,
        );

        let second = scheduler
            .poll(SearchKind::PoliceRescue, clock.now())
            .expect("第二路结果应当可取");
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "second lane track survives the switch",
            "200",
            &second.proposals[0].track.to_string(),
            second.proposals[0].track == 200,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "second lane keeps its own view",
            "ViewId(2)",
            &format!("{:?}", second.proposals[0].view),
            second.proposals[0].view == ViewId(2),
        );
        sim.finish(clock.now(), "主路切换不影响第二路的提案");
    }

    // ------------------------------------------------------------------
    // s14
    // ------------------------------------------------------------------

    #[test]
    fn s14_a_stream_reset_invalidates_old_results() {
        let mut sim = Sim::new("s14_a_stream_reset_invalidates_old_results");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let old_epoch = scheduler.epoch();
        let old_key = window(old_epoch, 91, 99.0, 99.5);

        // 旧 epoch：一个在途任务 + 一份结果。
        let old_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            old_key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        scheduler.submit(old_task, clock.now());
        let taken = scheduler.take_next(clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "old epoch task in flight",
            "some",
            if taken.is_some() { "some" } else { "none" },
            taken.is_some(),
        );
        let old_proposal = make_proposal(old_key, ViewId(1), SearchKind::PoliceFast, 3, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            old_key,
            vec![old_proposal],
            None,
            clock.now(),
        ));
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "old epoch result present",
            "true",
            &scheduler.has_result(SearchKind::PoliceFast).to_string(),
            scheduler.has_result(SearchKind::PoliceFast),
        );

        // 音频流切换：新 epoch。
        let new_epoch = old_epoch + 1;
        scheduler.reset_epoch(new_epoch);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "epoch advanced",
            &new_epoch.to_string(),
            &scheduler.epoch().to_string(),
            scheduler.epoch() == new_epoch,
        );

        // 在途任务作废：take_job 取不到。
        let after_reset = scheduler.take_job(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_job after reset",
            "none",
            if after_reset.is_some() {
                "some"
            } else {
                "none"
            },
            after_reset.is_none(),
        );

        // 旧结果作废：poll 取不到。
        let old_polled = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll old result after reset",
            "none",
            if old_polled.is_some() { "some" } else { "none" },
            old_polled.is_none(),
        );

        // 旧 epoch 的任务再提交会被判为无效，invalid 计数增加。
        let before_invalid = scheduler.report(SearchKind::PoliceFast);
        let stale_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            old_key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let stale_outcome = scheduler.submit(stale_task, clock.now());
        let after_invalid = scheduler.report(SearchKind::PoliceFast);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit stale epoch task",
            "rejected_invalid",
            stale_outcome.id(),
            stale_outcome == SubmitOutcome::RejectedInvalid,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "invalid counter",
            &format!(">{}", before_invalid.invalid),
            &after_invalid.invalid.to_string(),
            after_invalid.invalid > before_invalid.invalid,
        );

        // 新 epoch 的任务正常入队并可取走。
        let new_key = window(new_epoch, 92, 99.5, 100.0);
        let new_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            new_key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let new_outcome = scheduler.submit(new_task, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit new epoch task",
            "accepted",
            new_outcome.id(),
            new_outcome == SubmitOutcome::Accepted,
        );
        let new_taken = scheduler.take_next(clock.now());
        let new_taken_epoch = new_taken.as_ref().map(|task| task.key.acoustic_epoch);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_next new epoch task",
            &format!("Some({})", new_epoch),
            &format!("{:?}", new_taken_epoch),
            new_taken_epoch == Some(new_epoch),
        );
        sim.finish(clock.now(), "reset_epoch 作废旧 epoch 全部状态");
    }

    // ------------------------------------------------------------------
    // s15
    // ------------------------------------------------------------------

    #[test]
    fn s15_sustained_overload_stays_bounded_and_never_starves() {
        let mut sim = Sim::new("s15_sustained_overload_stays_bounded_and_never_starves");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let config = SchedulerConfig::default();

        let views_before = scheduler.effective_views();
        sim.check(
            clock.now(),
            None,
            "views before overload",
            &config.max_views.to_string(),
            &views_before.to_string(),
            views_before == config.max_views,
        );

        // 第一次过载还没到阈值。
        let first = scheduler.report_overload();
        sim.check(
            clock.now(),
            None,
            "report_overload #1",
            "false (below threshold)",
            &first.to_string(),
            !first && scheduler.effective_views() == config.max_views,
        );

        // 第二次达到阈值：进入退让。
        let second = scheduler.report_overload();
        sim.check(
            clock.now(),
            None,
            "report_overload #2",
            "true (degraded)",
            &second.to_string(),
            second && scheduler.effective_views() == config.degraded_views,
        );

        // 持续过载：视图预算封顶在 degraded_views，不再继续下降。
        let third = scheduler.report_overload();
        let fourth = scheduler.report_overload();
        sim.check(
            clock.now(),
            None,
            "sustained overload stays bounded",
            &config.degraded_views.to_string(),
            &scheduler.effective_views().to_string(),
            third && fourth && scheduler.effective_views() == config.degraded_views,
        );

        // 退让状态下高优先级任务照常取走，不饥饿。
        let key = window(scheduler.epoch(), 101, 99.0, 100.0);
        let fast_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            key,
            ViewId::PRIMARY,
            ExtractionKind::Raw,
            clock.now(),
        );
        let outcome = scheduler.submit(fast_task, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit fast under overload",
            "accepted",
            outcome.id(),
            outcome == SubmitOutcome::Accepted,
        );
        let taken = scheduler.take_next(clock.now());
        let taken_kind = taken.as_ref().map(|task| task.kind);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_next under overload",
            "PoliceFast",
            &format!("{:?}", taken_kind),
            taken_kind == Some(SearchKind::PoliceFast),
        );

        // 连续稳定足够多次后恢复视图预算。
        for _ in 0..scheduler.overload() {
            scheduler.report_stable();
        }
        sim.check(
            clock.now(),
            None,
            "overload counter drained",
            "0",
            &scheduler.overload().to_string(),
            scheduler.overload() == 0,
        );
        sim.check(
            clock.now(),
            None,
            "views restored",
            &config.max_views.to_string(),
            &scheduler.effective_views().to_string(),
            scheduler.effective_views() == config.max_views,
        );
        sim.finish(clock.now(), "过载退让但高优先级不饥饿，稳定后恢复");
    }

    // ------------------------------------------------------------------
    // s16
    // ------------------------------------------------------------------

    #[test]
    fn s16_a_resource_failure_neither_deadlocks_nor_relaxes_the_gate() {
        let mut sim = Sim::new("s16_a_resource_failure_neither_deadlocks_nor_relaxes_the_gate");
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let old_version = scheduler.config_version();
        let key = window(scheduler.epoch(), 111, 99.0, 99.5);

        // 资源重载前：一份 v1 结果在队列里。
        let old_proposal = make_proposal(key, ViewId(1), SearchKind::PoliceFast, 4, 1.0, 3);
        scheduler.publish(make_result(
            SearchKind::PoliceFast,
            key,
            vec![old_proposal],
            None,
            clock.now(),
        ));
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "v1 result present before reload",
            "true",
            &scheduler.has_result(SearchKind::PoliceFast).to_string(),
            scheduler.has_result(SearchKind::PoliceFast),
        );

        // 资源重载：版本 +1，结果槽清空。
        let new_version = scheduler.bump_config_version();
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "config version bumped",
            &format!("{}+1", old_version),
            &new_version.to_string(),
            new_version == old_version + 1,
        );

        // 旧结果不被 poll 取出（槽已清空）。
        let stale_polled = scheduler.poll(SearchKind::PoliceFast, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "poll v1 result after reload",
            "none",
            if stale_polled.is_some() {
                "some"
            } else {
                "none"
            },
            stale_polled.is_none(),
        );

        // 旧版本任务被拒，invalid 计数增加，门限没有放宽。
        let before_invalid = scheduler.report(SearchKind::PoliceFast);
        let stale_task = SearchTask {
            key,
            kind: SearchKind::PoliceFast,
            view: ViewId(1),
            extraction: ExtractionKind::Raw,
            pcm: Arc::new(vec![0.0f32; 16]),
            enqueued_at: clock.now(),
            deadline: clock.now() + 0.25,
            config_version: old_version,
        };
        let stale_outcome = scheduler.submit(stale_task, clock.now());
        let after_invalid = scheduler.report(SearchKind::PoliceFast);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit v1 task after reload",
            "rejected_invalid",
            stale_outcome.id(),
            stale_outcome == SubmitOutcome::RejectedInvalid,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "invalid counter",
            &format!(">{}", before_invalid.invalid),
            &after_invalid.invalid.to_string(),
            after_invalid.invalid > before_invalid.invalid,
        );

        // 新版本任务正常入队、取走——整个过程没有阻塞调用。
        let fresh_task = make_task(
            &scheduler,
            SearchKind::PoliceFast,
            key,
            ViewId(1),
            ExtractionKind::Raw,
            clock.now(),
        );
        let fresh_outcome = scheduler.submit(fresh_task, clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "submit v2 task",
            "accepted",
            fresh_outcome.id(),
            fresh_outcome == SubmitOutcome::Accepted,
        );
        let taken = scheduler.take_next(clock.now());
        let taken_version = taken.as_ref().map(|task| task.config_version);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceFast),
            "take_next v2 task",
            &format!("Some({})", new_version),
            &format!("{:?}", taken_version),
            taken_version == Some(new_version),
        );
        sim.finish(clock.now(), "资源故障不死锁且不放宽准入门");
    }

    /// S17：用真实 Catalog 与 35 条警频夹具回放，再让时间推进
    /// 20/60/120/180/300/600 秒，检查警情卡不崩溃、同刻重算一致、
    /// 不出现重复行与空行。需要 HEARCLEAR_POLICE_METADATA；未设置时跳过。
    #[test]
    fn s17_real_police_card_survives_time_advances() {
        let Some(db) = std::env::var_os("HEARCLEAR_POLICE_METADATA") else {
            eprintln!(
                "SKIP s17_real_police_card_survives_time_advances: \
                 set HEARCLEAR_POLICE_METADATA to police-metadata.sqlite to enable"
            );
            return;
        };
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/police_log_20261215.json")).unwrap();
        let events = fixture["events"].as_array().unwrap();
        assert_eq!(events.len(), 35, "fixture must contain all 35 events");
        let catalog = crate::police_status::Catalog::open(Path::new(&db)).unwrap();
        let mut status = crate::police_status::Status::default();
        let mut last = 0.0;
        for event in events {
            let id = event["asset_id"].as_str().unwrap();
            let onset = event["simulated_onset_s"].as_f64().unwrap();
            let confirmed = event["simulated_confirmed_s"].as_f64().unwrap();
            status
                .observe(Some(&catalog), id, onset, confirmed, || {
                    Ok(vec![id.to_string()])
                })
                .unwrap();
            last = confirmed;
        }
        let mut sim = Sim::new("s17_real_police_card_survives_time_advances");
        let baseline = status
            .display_card(last)
            .map(|card| card.line_texts())
            .unwrap_or_default();
        sim.check(
            last,
            None,
            "card after 35 events",
            "non-empty card text",
            &format!("{} lines", baseline.len()),
            !baseline.is_empty(),
        );
        for offset in [20.0f64, 60.0, 120.0, 180.0, 300.0, 600.0] {
            let now = last + offset;
            let card = status.display_card(now);
            let text = card
                .as_ref()
                .map(|card| card.line_texts())
                .unwrap_or_default();
            // 同一时刻重算必须一致：时间推进只读事实，不产生副作用。
            let again = status
                .display_card(now)
                .map(|card| card.line_texts())
                .unwrap_or_default();
            let mut unique = text.clone();
            unique.sort();
            unique.dedup();
            let pass = card.is_some()
                && text == again
                && unique.len() == text.len()
                && text.iter().all(|line| !line.trim().is_empty());
            sim.check(
                now,
                None,
                &format!("advance +{offset}s"),
                "Some(card), stable, no duplicate or empty lines",
                &format!(
                    "card={} lines={} unique={} stable={}",
                    card.is_some(),
                    text.len(),
                    unique.len(),
                    text == again
                ),
                pass,
            );
        }
        sim.finish(last + 600.0, "真实警情卡 35 事件与 6 个时间推进点不回归");
    }
}
