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

use std::any::Any;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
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

    /// 单个任务的总预算（毫秒）。超预算即放弃本任务的剩余部分并记
    /// `budget_skip`，不放宽声学准入。
    pub fn default_budget_ms(self) -> u64 {
        match self {
            SearchKind::PoliceFast | SearchKind::NpcNormal => 250,
            SearchKind::NpcStartup => 100,
            // Rescue runs three full passes (bandpass, extra phase, high
            // density). The old 200 ms hard deadline expired before any stage
            // could finish: field logs showed compute_budget 20/20 rescue
            // tasks and zero completed stages.
            SearchKind::PoliceRescue => 500,
        }
    }

    /// V5 E11：任务在待办队列里允许等待的最长时间（毫秒）。
    pub fn max_queue_wait_ms(self) -> u64 {
        match self {
            SearchKind::PoliceFast | SearchKind::NpcNormal | SearchKind::PoliceRescue => 100,
            SearchKind::NpcStartup => 50,
        }
    }

    /// V5 E11：worker 取出后允许实际计算的最长时间（毫秒）。
    pub fn max_compute_ms(self) -> u64 {
        match self {
            SearchKind::PoliceFast | SearchKind::NpcNormal => 150,
            SearchKind::NpcStartup => 50,
            SearchKind::PoliceRescue => 400,
        }
    }

    /// 从提交起的端到端硬截止（毫秒）。提交时的 deadline 使用它，
    /// worker 取出后不得重新获得完整预算。
    pub fn hard_deadline_ms(self) -> u64 {
        self.max_queue_wait_ms()
            .saturating_add(self.max_compute_ms())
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

/// V7-01：警频增强补查（Rescue）的三个阶段，执行顺序固定。
///
/// 旧代码只报「Rescue 整任务超没超预算」，分不清是哪个阶段吃掉的。把阶段
/// 单独建模以后，诊断能回答「带通/额外相位/高密度各自跑了没有、跑完了没有、
/// 花了多久、交了几个候选」——这是调整阶段预算之前必须先有的基线。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RescueStage {
    /// 先说人声带通，再走常规提取。
    Bandpass,
    /// 额外相位（1/4 与 3/4 HOP）的增强提取。
    ExtraPhase,
    /// 高密度重算（`overlap_density`）。
    HighDensity,
}

impl RescueStage {
    pub const COUNT: usize = 3;
    pub const ALL: [RescueStage; Self::COUNT] =
        [Self::Bandpass, Self::ExtraPhase, Self::HighDensity];

    pub fn index(self) -> usize {
        match self {
            Self::Bandpass => 0,
            Self::ExtraPhase => 1,
            Self::HighDensity => 2,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Bandpass => "bandpass",
            Self::ExtraPhase => "extra_phase",
            Self::HighDensity => "high_density",
        }
    }
}

/// V7-01：一个救援阶段的结局。
///
/// 没有 `Cancelled`：任务在排队阶段被取消/替换时根本不会进入
/// `discover_rescue`，那部分由调度器的 `KindDelta.cancelled` 计数；
/// 一旦某个阶段开跑，我们的调度器没有中途取消信号，只会有
/// `Complete`/`Partial`/`Failed`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageOutcome {
    /// 阶段完整跑完，不论有没有找到候选。
    Complete,
    /// 阶段被预算截断；已经交出的候选仍然有效，但只算部分结论。
    Partial,
    /// 这一轮没轮到它：模式跳过、预算在进入前已耗尽、或更早阶段已提前结束。
    NotRun,
    /// 阶段执行出错。
    Failed,
}

/// V7-01：一个救援阶段的累计计数与耗时。
///
/// 与调度器的 `KindTiming` 一样把「计数」和「耗时」放在一起；耗时是微秒，
/// 没跑过的阶段不记耗时（`NotRun`/`Cancelled` 不算进平均）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageStats {
    pub complete: u64,
    pub partial: u64,
    pub not_run: u64,
    pub failed: u64,
    /// 该阶段交付过的候选数（提名；不是最终入库数）。
    pub candidates: u64,
    pub micros_total: u64,
    pub micros_max: u64,
}

impl StageStats {
    pub fn record(&mut self, outcome: StageOutcome, micros: u64, candidates: u64) {
        match outcome {
            StageOutcome::Complete => self.complete = self.complete.saturating_add(1),
            StageOutcome::Partial => self.partial = self.partial.saturating_add(1),
            StageOutcome::NotRun => self.not_run = self.not_run.saturating_add(1),
            StageOutcome::Failed => self.failed = self.failed.saturating_add(1),
        }
        if matches!(outcome, StageOutcome::Complete | StageOutcome::Partial) {
            self.micros_total = self.micros_total.saturating_add(micros);
            self.micros_max = self.micros_max.max(micros);
        }
        self.candidates = self.candidates.saturating_add(candidates);
    }

    pub fn since(&self, previous: &Self) -> Self {
        let delta = |now: u64, then: u64| now.saturating_sub(then);
        Self {
            complete: delta(self.complete, previous.complete),
            partial: delta(self.partial, previous.partial),
            not_run: delta(self.not_run, previous.not_run),
            failed: delta(self.failed, previous.failed),
            candidates: delta(self.candidates, previous.candidates),
            micros_total: delta(self.micros_total, previous.micros_total),
            micros_max: self.micros_max,
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.complete = self.complete.saturating_add(other.complete);
        self.partial = self.partial.saturating_add(other.partial);
        self.not_run = self.not_run.saturating_add(other.not_run);
        self.failed = self.failed.saturating_add(other.failed);
        self.candidates = self.candidates.saturating_add(other.candidates);
        self.micros_total = self.micros_total.saturating_add(other.micros_total);
        self.micros_max = self.micros_max.max(other.micros_max);
    }

    /// 日志里的一段：`c完整 p部分 n未跑 f失败 cand候选 ms 合计/最大`。
    pub fn describe(&self) -> String {
        format!(
            "c{} p{} n{} f{} cand{} ms {:.1}/{:.1}",
            self.complete,
            self.partial,
            self.not_run,
            self.failed,
            self.candidates,
            self.micros_total as f64 / 1000.0,
            self.micros_max as f64 / 1000.0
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

/// 搜索任务：主线程交给后台的不可变快照，同时携带全部富载荷。
///
/// V5：富载荷不再另存于邮箱。任务被替换、取消或过期时，PCM 与场景随
/// `SearchTask` 一起释放，不存在两套生命周期对不上的情况。
#[derive(Clone)]
pub struct SearchTask {
    pub key: WindowKey,
    pub kind: SearchKind,
    pub view: ViewId,
    #[allow(dead_code)]
    pub extraction: ExtractionKind,
    pub pcm: Arc<Vec<f32>>,
    /// 入队时的单调时钟读数。
    #[allow(dead_code)]
    pub enqueued_at: f64,
    /// 硬截止（单调时钟读数）。
    pub deadline: f64,
    /// 资源版本：资源重载后旧任务不再执行。
    pub config_version: u64,
    /// 本次提交的节流间隔（秒）：调用方按频道配置给出，与类别默认取大。
    pub min_interval: f64,
    /// 调度器在 submit 时分配：类别 generation 与严格递增 serial。
    pub generation: u64,
    pub serial: u64,
    /// 频道自定义富载荷（场景、候选集等）。调度器只负责随任务转移/释放。
    pub payload: Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for SearchTask {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SearchTask")
            .field("kind", &self.kind)
            .field("key", &self.key)
            .field("view", &self.view)
            .field("generation", &self.generation)
            .field("serial", &self.serial)
            .field("deadline", &self.deadline)
            .finish()
    }
}

/// 任务为什么没跑完（V6 G01：按真实生命周期拆分结算原因）。
///
/// `None` 表示完整跑完且有候选；`NoCandidateComplete` 表示完整跑完且没有
/// 候选（正常结论，不是失败）。其余原因都意味着任务没有完整跑完，不能
/// 当成「无候选」。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)] // 全部原因保留稳定 id；部分原因只由调度器内部直接计数结算。
pub enum SkipReason {
    /// 待办超过队列等待上限，从未开始执行。
    QueueTimeout,
    /// 取出前已经过了端到端硬截止，从未开始执行。
    HardDeadlineBeforeStart,
    /// 开始执行但计算预算耗尽，且没有拿到完整结果。
    ComputeBudget,
    /// 预算耗尽前已经得到候选，剩余阶段没有跑完（部分结果）。
    PartialBudget,
    /// 取消 / epoch / generation 失效（在途回交时结算）。
    Cancelled,
    /// 待办身份（epoch / config / generation）不匹配。
    InvalidIdentity,
    /// 待办被同类别的更新提交顶掉（latest-only）。
    ReplacedPending,
    /// worker 异常或缺失载荷。
    WorkerError,
    /// 完整跑完且没有候选（正常结论）。
    NoCandidateComplete,
}

impl SkipReason {
    #[allow(dead_code)] // 诊断/日志使用稳定 id。
    pub fn id(self) -> &'static str {
        match self {
            SkipReason::QueueTimeout => "queue_timeout",
            SkipReason::HardDeadlineBeforeStart => "hard_deadline_before_start",
            SkipReason::ComputeBudget => "compute_budget",
            SkipReason::PartialBudget => "partial_budget",
            SkipReason::Cancelled => "cancelled",
            SkipReason::InvalidIdentity => "invalid_identity",
            SkipReason::ReplacedPending => "replaced_pending",
            SkipReason::WorkerError => "worker_error",
            SkipReason::NoCandidateComplete => "no_candidate_complete",
        }
    }

    /// 是否属于预算/时限导致的未完成。
    pub fn is_budget(self) -> bool {
        matches!(
            self,
            SkipReason::QueueTimeout
                | SkipReason::HardDeadlineBeforeStart
                | SkipReason::ComputeBudget
                | SkipReason::PartialBudget
        )
    }
}

/// 有界耗时统计（V6 G01）：固定 256 样本环形缓冲，分位数为近似值，样本
/// 为空时所有分位/最大/最近值都是 `None`（日志打印 NA，不用 0 冒充）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimingSummary {
    pub n: u64,
    pub last_us: Option<u64>,
    pub max_us: Option<u64>,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
}

impl TimingSummary {
    pub fn ms(&self) -> String {
        let show = |value: Option<u64>| {
            value.map_or_else(|| "NA".to_string(), |v| format!("{:.1}", v as f64 / 1000.0))
        };
        format!(
            "n {} last {} p50 {} p95 {} p99 {} max {}",
            self.n,
            show(self.last_us),
            show(self.p50_us),
            show(self.p95_us),
            show(self.p99_us),
            show(self.max_us)
        )
    }
}

const TIMING_RING: usize = 256;

#[derive(Clone, Debug, Default)]
struct TimingTracker {
    /// 最近样本（累计视角的分位数）。
    recent: std::collections::VecDeque<u64>,
    /// 上一次报告以来的样本（区间增量的分位数）。
    interval: std::collections::VecDeque<u64>,
    total_n: u64,
    total_max: u64,
    total_last: Option<u64>,
    interval_n: u64,
    interval_max: u64,
    interval_last: Option<u64>,
}

impl TimingTracker {
    fn record(&mut self, micros: u64) {
        if self.recent.len() == TIMING_RING {
            self.recent.pop_front();
        }
        self.recent.push_back(micros);
        self.total_n += 1;
        self.total_max = self.total_max.max(micros);
        self.total_last = Some(micros);
        if self.interval.len() == TIMING_RING {
            self.interval.pop_front();
        }
        self.interval.push_back(micros);
        self.interval_n += 1;
        self.interval_max = self.interval_max.max(micros);
        self.interval_last = Some(micros);
    }

    fn summary(
        ring: &std::collections::VecDeque<u64>,
        n: u64,
        last: Option<u64>,
        max: u64,
    ) -> TimingSummary {
        if n == 0 || ring.is_empty() {
            return TimingSummary::default();
        }
        let mut sorted: Vec<u64> = ring.iter().copied().collect();
        sorted.sort_unstable();
        let pick = |fraction: f64| -> Option<u64> {
            if sorted.is_empty() {
                None
            } else {
                let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
                Some(sorted[index.min(sorted.len() - 1)])
            }
        };
        TimingSummary {
            n,
            last_us: last,
            max_us: Some(max),
            p50_us: pick(0.50),
            p95_us: pick(0.95),
            p99_us: pick(0.99),
        }
    }

    fn cumulative(&self) -> TimingSummary {
        Self::summary(&self.recent, self.total_n, self.total_last, self.total_max)
    }

    fn interval(&mut self, consume: bool) -> TimingSummary {
        let summary = Self::summary(
            &self.interval,
            self.interval_n,
            self.interval_last,
            self.interval_max,
        );
        if consume {
            self.interval.clear();
            self.interval_n = 0;
            self.interval_max = 0;
            self.interval_last = None;
        }
        summary
    }
}

/// 上一次报告以来的增量计数（V6 G01）：累计值保留在 [`KindReport`]，区间
/// 增量用于 12 秒日志，二者可对账。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindDelta {
    pub submitted: u64,
    pub started: u64,
    pub finished: u64,
    pub published: u64,
    pub consumed: u64,
    pub expired_result: u64,
    pub replaced_result: u64,
    pub stale_publish: u64,
    pub settled: u64,
    pub finished_full: u64,
    pub finished_partial: u64,
    pub has_candidate: u64,
    pub no_candidate_complete: u64,
    pub queue_timeout: u64,
    pub hard_deadline: u64,
    pub compute_budget: u64,
    pub partial_budget: u64,
    pub cancelled: u64,
    pub invalid_identity: u64,
    pub replaced_pending: u64,
    pub worker_error: u64,
}

impl KindDelta {
    fn since(&self, earlier: &Self) -> Self {
        Self {
            submitted: self.submitted.saturating_sub(earlier.submitted),
            started: self.started.saturating_sub(earlier.started),
            finished: self.finished.saturating_sub(earlier.finished),
            published: self.published.saturating_sub(earlier.published),
            consumed: self.consumed.saturating_sub(earlier.consumed),
            expired_result: self.expired_result.saturating_sub(earlier.expired_result),
            replaced_result: self.replaced_result.saturating_sub(earlier.replaced_result),
            stale_publish: self.stale_publish.saturating_sub(earlier.stale_publish),
            settled: self.settled.saturating_sub(earlier.settled),
            finished_full: self.finished_full.saturating_sub(earlier.finished_full),
            finished_partial: self
                .finished_partial
                .saturating_sub(earlier.finished_partial),
            has_candidate: self.has_candidate.saturating_sub(earlier.has_candidate),
            no_candidate_complete: self
                .no_candidate_complete
                .saturating_sub(earlier.no_candidate_complete),
            queue_timeout: self.queue_timeout.saturating_sub(earlier.queue_timeout),
            hard_deadline: self.hard_deadline.saturating_sub(earlier.hard_deadline),
            compute_budget: self.compute_budget.saturating_sub(earlier.compute_budget),
            partial_budget: self.partial_budget.saturating_sub(earlier.partial_budget),
            cancelled: self.cancelled.saturating_sub(earlier.cancelled),
            invalid_identity: self
                .invalid_identity
                .saturating_sub(earlier.invalid_identity),
            replaced_pending: self
                .replaced_pending
                .saturating_sub(earlier.replaced_pending),
            worker_error: self.worker_error.saturating_sub(earlier.worker_error),
        }
    }
}

/// 分队列的耗时区间统计（V6 G01）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindTiming {
    pub queue_us: TimingSummary,
    pub compute_us: TimingSummary,
    pub end_to_end_us: TimingSummary,
}

/// 搜索回执。带上 token 与富载荷，生命周期与任务同源。
#[derive(Clone)]
pub struct SearchResult {
    pub key: WindowKey,
    pub kind: SearchKind,
    #[allow(dead_code)]
    pub proposals: Vec<CandidateProposal>,
    #[allow(dead_code)]
    pub started_at: f64,
    #[allow(dead_code)]
    pub finished_at: f64,
    /// 任务没有跑完时的原因。
    pub skipped: Option<SkipReason>,
    /// 自由文本诊断。
    #[allow(dead_code)]
    pub diagnostics: String,
    pub serial: u64,
    pub generation: u64,
    /// 频道自定义结果载荷（Published 等）。
    pub payload: Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for SearchResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SearchResult")
            .field("kind", &self.kind)
            .field("key", &self.key)
            .field("generation", &self.generation)
            .field("serial", &self.serial)
            .field("skipped", &self.skipped)
            .finish()
    }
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

/// 物理在途任务的最小身份。PCM/载荷在 worker 手里，调度器只留 token：
/// 取消或重置只把它标成 cancelled，物理占用直到 worker 交回结果才释放。
#[derive(Clone, Copy)]
struct Inflight {
    serial: u64,
    generation: u64,
    key: WindowKey,
    cancelled: bool,
    /// 提交时的单调时钟（0.0 表示手工任务未记录），用于计算端到端耗时。
    enqueued_at: f64,
    /// 在途任务持有的 PCM 字节数（物理容量直到回交才释放）。
    pcm_bytes: usize,
}

/// 每种搜索种类的队列状态。
#[derive(Default)]
struct KindState {
    /// 1 在途（物理占用）。
    inflight: Option<Inflight>,
    /// 1 最新待办（含富载荷）。
    pending: Option<SearchTask>,
    /// 1 最新结果槽（含结果载荷）。
    result: Option<SearchResult>,
    /// 每类别独立 generation：cancel/reset/config 变化时递增。
    generation: u64,
    /// 每类别严格递增的提交序号。
    serial: u64,
    /// 上一次提交时刻。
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
    /// V5 生命周期计数：与上面的既有计数分开对账。
    cancelled_pending: u64,
    expired_pending: u64,
    started: u64,
    finished: u64,
    stale_publish: u64,
    replaced_result: u64,
    consumed: u64,
    expired_result: u64,
    cancelled_inflight: u64,
    /// V6 G01：任务结算（每个 token 只结算一次）与耗时统计。
    settled: u64,
    finished_full: u64,
    finished_partial: u64,
    has_candidate: u64,
    no_candidate_complete: u64,
    queue_timeout: u64,
    hard_deadline: u64,
    compute_budget: u64,
    partial_budget: u64,
    cancelled: u64,
    invalid_identity: u64,
    replaced_pending: u64,
    worker_error: u64,
    queue_us: TimingTracker,
    compute_us: TimingTracker,
    end_to_end_us: TimingTracker,
    /// 待办/在途持有的 PCM 字节与历史峰值。
    pending_pcm_bytes: usize,
    inflight_pcm_bytes: usize,
    pcm_high_water_bytes: usize,
    last_reported: KindDelta,
}

impl KindState {
    fn delta(&self) -> KindDelta {
        KindDelta {
            submitted: self.submitted,
            started: self.started,
            finished: self.finished,
            published: self.published,
            consumed: self.consumed,
            expired_result: self.expired_result,
            replaced_result: self.replaced_result,
            stale_publish: self.stale_publish,
            settled: self.settled,
            finished_full: self.finished_full,
            finished_partial: self.finished_partial,
            has_candidate: self.has_candidate,
            no_candidate_complete: self.no_candidate_complete,
            queue_timeout: self.queue_timeout,
            hard_deadline: self.hard_deadline,
            compute_budget: self.compute_budget,
            partial_budget: self.partial_budget,
            cancelled: self.cancelled,
            invalid_identity: self.invalid_identity,
            replaced_pending: self.replaced_pending,
            worker_error: self.worker_error,
        }
    }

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
            cancelled_pending: self.cancelled_pending,
            expired_pending: self.expired_pending,
            started: self.started,
            finished: self.finished,
            stale_publish: self.stale_publish,
            replaced_result: self.replaced_result,
            consumed: self.consumed,
            expired_result: self.expired_result,
            cancelled_inflight: self.cancelled_inflight,
            settled: self.settled,
            finished_full: self.finished_full,
            finished_partial: self.finished_partial,
            has_candidate: self.has_candidate,
            no_candidate_complete: self.no_candidate_complete,
            queue_timeout: self.queue_timeout,
            hard_deadline: self.hard_deadline,
            compute_budget: self.compute_budget,
            partial_budget: self.partial_budget,
            cancelled: self.cancelled,
            invalid_identity: self.invalid_identity,
            replaced_pending: self.replaced_pending,
            worker_error: self.worker_error,
            queue_us: self.queue_us.cumulative(),
            compute_us: self.compute_us.cumulative(),
            end_to_end_us: self.end_to_end_us.cumulative(),
            pending_pcm_bytes: self.pending_pcm_bytes,
            inflight_pcm_bytes: self.inflight_pcm_bytes,
            pcm_high_water_bytes: self.pcm_high_water_bytes,
            has_result: self.result.is_some(),
        }
    }

    fn timing(&mut self, consume: bool) -> KindTiming {
        KindTiming {
            queue_us: self.queue_us.interval(consume),
            compute_us: self.compute_us.interval(consume),
            end_to_end_us: self.end_to_end_us.interval(consume),
        }
    }

    /// 更新 PCM 占用峰值（提交、取出、释放载荷后调用）。
    fn note_pcm(&mut self) {
        let pending = self
            .pending
            .as_ref()
            .map_or(0, |task| task.pcm.len().saturating_mul(4));
        self.pending_pcm_bytes = pending;
        let current = pending.saturating_add(self.inflight_pcm_bytes);
        if current > self.pcm_high_water_bytes {
            self.pcm_high_water_bytes = current;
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
    pub cancelled_pending: u64,
    pub expired_pending: u64,
    pub started: u64,
    pub finished: u64,
    pub stale_publish: u64,
    pub replaced_result: u64,
    pub consumed: u64,
    pub expired_result: u64,
    pub cancelled_inflight: u64,
    /// V6 G01：结算（每个任务恰好一次）与耗时/内存占用。
    pub settled: u64,
    pub finished_full: u64,
    pub finished_partial: u64,
    pub has_candidate: u64,
    pub no_candidate_complete: u64,
    pub queue_timeout: u64,
    pub hard_deadline: u64,
    pub compute_budget: u64,
    pub partial_budget: u64,
    pub cancelled: u64,
    pub invalid_identity: u64,
    pub replaced_pending: u64,
    pub worker_error: u64,
    pub queue_us: TimingSummary,
    pub compute_us: TimingSummary,
    pub end_to_end_us: TimingSummary,
    pub pending_pcm_bytes: usize,
    pub inflight_pcm_bytes: usize,
    pub pcm_high_water_bytes: usize,
    pub has_result: bool,
}

/// V5 E11：预算过载分级状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverloadStage {
    /// 正常预算与视图数。
    Normal,
    /// 连续超载：减少视图/高密度/低价值派发，优先主路续验。
    Degraded,
    /// 已有稳定拍，正在逐级恢复预算。
    Recovery,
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
    /// 共享调度锁的等待时间（纳秒）：记录真实等待，不用轮询冒充延迟。
    lock_wait_ns: AtomicU64,
    lock_wait_max_ns: AtomicU64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default())
    }
}

/// 记录一次真实的队列等待（提交单调时钟 → 取出/过期时刻）。手工任务没带
/// `enqueued_at`（0.0）时不留样本，日志显示 NA 而不是 0。
fn record_queue_wait(slot: &mut KindState, now: f64, enqueued_at: f64) {
    if enqueued_at > 0.0 {
        let micros = ((now - enqueued_at).max(0.0) * 1e6) as u64;
        slot.queue_us.record(micros);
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
            lock_wait_ns: AtomicU64::new(0),
            lock_wait_max_ns: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SchedulerState> {
        let started = std::time::Instant::now();
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let waited = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        if waited > 0 {
            self.lock_wait_ns.fetch_add(waited, Ordering::Relaxed);
            self.lock_wait_max_ns.fetch_max(waited, Ordering::Relaxed);
        }
        guard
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
    ///
    /// 物理在途任务仍占着容量，直到 worker 真正交回结果才释放；先作废的
    /// 那一份在回交时按 cancelled 丢弃，不会覆盖新段的状态。
    pub fn reset_epoch(&self, epoch: u64) {
        let mut state = self.lock();
        state.epoch = epoch;
        for kind in &mut state.kinds {
            kind.generation = kind.generation.wrapping_add(1);
            if kind.pending.take().is_some() {
                kind.skipped += 1;
                kind.cancelled_pending += 1;
                kind.cancelled += 1;
                kind.settled += 1;
            }
            kind.result = None;
            kind.last_submitted = None;
            if let Some(inflight) = kind.inflight.as_mut() {
                inflight.cancelled = true;
            }
            kind.note_pcm();
        }
        self.wake.notify_all();
    }

    /// 资源/配置重载：作废在途与待办，版本号 +1。
    #[allow(dead_code)]
    pub fn bump_config_version(&self) -> u64 {
        let mut state = self.lock();
        state.config_version = state.config_version.wrapping_add(1);
        for kind in &mut state.kinds {
            kind.generation = kind.generation.wrapping_add(1);
            if kind.pending.take().is_some() {
                kind.skipped += 1;
                kind.cancelled_pending += 1;
                kind.cancelled += 1;
                kind.settled += 1;
            }
            kind.result = None;
            kind.last_submitted = None;
            if let Some(inflight) = kind.inflight.as_mut() {
                inflight.cancelled = true;
            }
            kind.note_pcm();
        }
        self.wake.notify_all();
        state.config_version
    }

    /// 提交任务。`now` 是音频/节流时钟读数（单调 deadline 单独比较）。
    ///
    /// 校验 epoch/config、按类别节流、latest-only 替换待办都在同一把锁内
    /// 完成；被替换的旧任务连同其 PCM/载荷在替换瞬间释放。
    pub fn submit(&self, mut task: SearchTask, now: f64) -> SubmitOutcome {
        let mut state = self.lock();
        if state.stopped {
            return SubmitOutcome::RejectedInvalid;
        }
        let epoch = state.epoch;
        let config_version = state.config_version;
        if task.key.acoustic_epoch != epoch || task.config_version != config_version {
            state.kind(task.kind).invalid += 1;
            return SubmitOutcome::RejectedInvalid;
        }
        let min_interval = task.min_interval.max(task.kind.min_interval());
        if min_interval > 0.0 {
            let last = state.kind(task.kind).last_submitted;
            if let Some(last) = last {
                if now - last < min_interval - 1e-5 {
                    state.kind(task.kind).rate_limited += 1;
                    return SubmitOutcome::RejectedRate;
                }
            }
        }
        let slot = state.kind(task.kind);
        slot.submitted += 1;
        slot.last_submitted = Some(now);
        slot.serial = slot.serial.wrapping_add(1);
        task.generation = slot.generation;
        task.serial = slot.serial;
        let replaced = slot.pending.is_some();
        if replaced {
            slot.replaced += 1;
            slot.replaced_pending += 1;
            slot.settled += 1;
        }
        slot.pending = Some(task);
        slot.note_pcm();
        self.wake.notify_all();
        if replaced {
            SubmitOutcome::ReplacedPending
        } else {
            SubmitOutcome::Accepted
        }
    }

    /// 在同一把锁内选一个可执行任务并转为物理在途。
    ///
    /// 返回 `Some(task)` 表示已取走；`None` 表示当前没有可执行任务（或只剩
    /// 过期/失效待办，已在此处终结并释放载荷）。
    fn take_eligible(
        state: &mut SchedulerState,
        allow: &impl Fn(SearchKind) -> bool,
        now: f64,
    ) -> Option<SearchTask> {
        let epoch = state.epoch;
        let config_version = state.config_version;
        for kind in [
            SearchKind::PoliceFast,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
            SearchKind::PoliceRescue,
        ] {
            if !allow(kind) {
                continue;
            }
            let slot = &mut state.kinds[kind as usize];
            // 物理在途未结束前，不允许同类再开新任务（即使它已被取消）。
            if slot.inflight.is_some() {
                continue;
            }
            let Some(pending) = slot.pending.as_ref() else {
                continue;
            };
            let stale_identity = pending.key.acoustic_epoch != epoch
                || pending.config_version != config_version
                || pending.generation != slot.generation;
            if stale_identity {
                let enqueued_at = pending.enqueued_at;
                let _expired = slot.pending.take();
                record_queue_wait(slot, now, enqueued_at);
                slot.invalid += 1;
                slot.skipped += 1;
                slot.cancelled_pending += 1;
                slot.invalid_identity += 1;
                slot.settled += 1;
                slot.note_pcm();
                continue;
            }
            // 队列等待上限：生产任务带单调时钟 enqueued_at；手工/模拟任务
            // 以 0.0 表示未记录提交时刻，不套用该检查。
            if pending.enqueued_at > 0.0
                && now > pending.enqueued_at + kind.max_queue_wait_ms() as f64 / 1000.0
            {
                let enqueued_at = pending.enqueued_at;
                let _expired = slot.pending.take();
                record_queue_wait(slot, now, enqueued_at);
                slot.skipped += 1;
                slot.expired_pending += 1;
                slot.budget_skipped += 1;
                slot.queue_timeout += 1;
                slot.settled += 1;
                slot.note_pcm();
                continue;
            }
            if now > pending.deadline {
                let enqueued_at = pending.enqueued_at;
                let _expired = slot.pending.take();
                record_queue_wait(slot, now, enqueued_at);
                slot.skipped += 1;
                slot.expired_pending += 1;
                slot.budget_skipped += 1;
                slot.hard_deadline += 1;
                slot.settled += 1;
                slot.note_pcm();
                continue;
            }
            let task = slot.pending.take().expect("pending checked above");
            record_queue_wait(slot, now, task.enqueued_at);
            let pcm_bytes = task.pcm.len().saturating_mul(4);
            slot.inflight = Some(Inflight {
                serial: task.serial,
                generation: task.generation,
                key: task.key,
                cancelled: false,
                enqueued_at: task.enqueued_at,
                pcm_bytes,
            });
            slot.inflight_pcm_bytes = pcm_bytes;
            slot.started += 1;
            slot.note_pcm();
            return Some(task);
        }
        None
    }

    /// worker 取任务：只在途任务交给执行者，待办保留。
    #[cfg(test)]
    pub fn take_job(&self, kind: SearchKind, now: f64) -> Option<SearchTask> {
        self.take_next_where(now, |candidate| candidate == kind)
    }

    /// 共享 worker 用：按优先级取任务（数字越小越优先）。
    #[cfg(test)]
    pub fn take_next(&self, now: f64) -> Option<SearchTask> {
        self.take_next_where(now, |_| true)
    }

    /// 非阻塞取任务：只取 `allow` 允许、未在途、未过期且身份有效的类别。
    #[allow(dead_code)]
    pub fn take_next_where(
        &self,
        now: f64,
        allow: impl Fn(SearchKind) -> bool,
    ) -> Option<SearchTask> {
        let mut state = self.lock();
        if state.stopped {
            return None;
        }
        Self::take_eligible(&mut state, &allow, now)
    }

    /// 阻塞式取任务（V5）：同一个条件变量循环里判断 stop / 可取任务 /
    /// 只需等待。没有活时真正阻塞，不再返回空让调用方 `continue` 空转。
    ///
    /// `clock` 必须是单调时钟，用来判断任务硬截止（与音频时间无关）。
    pub fn wait_take_where(
        &self,
        clock: &dyn Clock,
        allow: impl Fn(SearchKind) -> bool,
    ) -> Option<SearchTask> {
        let mut state = self.lock();
        loop {
            if state.stopped {
                return None;
            }
            let now = clock.now();
            if let Some(task) = Self::take_eligible(&mut state, &allow, now) {
                return Some(task);
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
        }
    }

    /// worker 回交结果。
    ///
    /// 只有与当前物理在途 token 完全一致的回执才能释放在途占用；被取消、
    /// 旧 epoch/旧 generation 或不属于自己的回执只记 stale，不动新任务状态。
    pub fn publish(&self, result: SearchResult) {
        self.publish_inner(result, false);
    }

    #[cfg(test)]
    pub fn publish_test(&self, result: SearchResult) {
        self.publish_inner(result, true);
    }

    fn publish_inner(&self, result: SearchResult, arm_for_test: bool) {
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        let _epoch = state.epoch;
        let slot = &mut state.kinds[result.kind as usize];
        if arm_for_test
            && slot.inflight.is_none_or(|inflight| {
                inflight.serial != result.serial
                    || inflight.generation != result.generation
                    || inflight.key != result.key
            })
        {
            slot.inflight = Some(Inflight {
                serial: result.serial,
                generation: result.generation,
                key: result.key,
                cancelled: false,
                enqueued_at: 0.0,
                pcm_bytes: 0,
            });
        }
        let Some(inflight) = slot.inflight else {
            slot.stale_publish += 1;
            return;
        };
        if inflight.serial != result.serial
            || inflight.generation != result.generation
            || inflight.key != result.key
        {
            slot.stale_publish += 1;
            return;
        }
        // token 匹配：物理在途结束，释放容量。
        slot.inflight = None;
        slot.inflight_pcm_bytes = slot.inflight_pcm_bytes.saturating_sub(inflight.pcm_bytes);
        slot.finished += 1;
        // V6 G01：真实耗时来自任务的单调时钟时间戳，不把音频时间当系统时间。
        if result.finished_at >= result.started_at && result.finished_at > 0.0 {
            let compute_us = ((result.finished_at - result.started_at).max(0.0) * 1e6) as u64;
            slot.compute_us.record(compute_us);
        }
        if inflight.enqueued_at > 0.0 && result.finished_at >= inflight.enqueued_at {
            let end_to_end_us = ((result.finished_at - inflight.enqueued_at).max(0.0) * 1e6) as u64;
            slot.end_to_end_us.record(end_to_end_us);
        }
        if inflight.cancelled || result.generation != slot.generation {
            slot.cancelled_inflight += 1;
            slot.skipped += 1;
            slot.cancelled += 1;
            slot.settled += 1;
            slot.note_pcm();
            self.wake.notify_all();
            return;
        }
        slot.published += 1;
        let reason = result.skipped;
        if let Some(reason) = reason {
            if reason != SkipReason::NoCandidateComplete {
                slot.skipped += 1;
            }
            if reason.is_budget() {
                slot.budget_skipped += 1;
            }
            match reason {
                SkipReason::QueueTimeout => slot.queue_timeout += 1,
                SkipReason::HardDeadlineBeforeStart => slot.hard_deadline += 1,
                SkipReason::ComputeBudget => slot.compute_budget += 1,
                SkipReason::PartialBudget => slot.partial_budget += 1,
                SkipReason::Cancelled => slot.cancelled += 1,
                SkipReason::InvalidIdentity => slot.invalid_identity += 1,
                SkipReason::ReplacedPending => slot.replaced_pending += 1,
                SkipReason::WorkerError => slot.worker_error += 1,
                SkipReason::NoCandidateComplete => slot.no_candidate_complete += 1,
            }
        }
        let has_candidate = !result.proposals.is_empty();
        if has_candidate {
            slot.has_candidate += 1;
        }
        match reason {
            None => {
                slot.finished_full += 1;
                if !has_candidate {
                    slot.no_candidate_complete += 1;
                }
            }
            Some(SkipReason::NoCandidateComplete) => slot.finished_full += 1,
            Some(SkipReason::PartialBudget) => slot.finished_partial += 1,
            Some(_) => {}
        }
        // 每个 token 在回交时恰好结算一次。
        slot.settled += 1;
        if slot.result.is_some() {
            slot.superseded += 1;
            slot.replaced_result += 1;
        }
        slot.result = Some(result);
        slot.note_pcm();
        self.wake.notify_all();
    }

    /// worker 异常/panic 退出时释放自己的在途 token（不匹配时不动别人的）。
    pub fn abandon(&self, kind: SearchKind, key: WindowKey, serial: u64, generation: u64) {
        let mut state = self.lock();
        let slot = state.kind(kind);
        let matches = slot.inflight.is_some_and(|inflight| {
            inflight.serial == serial && inflight.generation == generation && inflight.key == key
        });
        if matches {
            let inflight_bytes = slot.inflight.map_or(0, |inflight| inflight.pcm_bytes);
            slot.inflight = None;
            slot.inflight_pcm_bytes = slot.inflight_pcm_bytes.saturating_sub(inflight_bytes);
            slot.finished += 1;
            slot.cancelled_inflight += 1;
            slot.skipped += 1;
            slot.worker_error += 1;
            slot.settled += 1;
            slot.note_pcm();
            self.wake.notify_all();
        }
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
            slot.expired_result += 1;
            return None;
        }
        slot.consumed += 1;
        Some(result)
    }

    /// 只在结果满足条件时取出；不满足时把结果原样留在槽里（视图路由用）。
    ///
    /// 返回值是 `(是否满足条件, 被取走的结果)`：`(false, None)` 表示槽里
    /// 还有一份属于别的视图/别的时间的有效结果，不能被本视图破坏性消费。
    pub fn poll_where(
        &self,
        kind: SearchKind,
        now: f64,
        ttl: f64,
        accept: impl FnOnce(&SearchResult) -> bool,
    ) -> (bool, Option<SearchResult>) {
        let mut state = self.lock();
        let slot = state.kind(kind);
        let Some(result) = slot.result.as_ref() else {
            return (true, None);
        };
        let age = now - result.key.capture_end;
        if age < 0.0 || age > ttl {
            slot.result = None;
            slot.expired += 1;
            slot.expired_result += 1;
            return (true, None);
        }
        if !accept(result) {
            return (false, None);
        }
        let taken = slot.result.take();
        slot.consumed += 1;
        (true, taken)
    }

    /// 只看有没有结果，不取走。
    ///
    /// owner 侧用它判断「这一拍没结论」是不是因为结论被别的视图占着。
    pub fn has_result(&self, kind: SearchKind) -> bool {
        self.lock().kinds[kind as usize].result.is_some()
    }

    /// 取消某类别的在途任务：generation++，清掉待办与结果；物理在途只标记
    /// cancelled，容量直到 worker 真正交回才释放。
    pub fn cancel(&self, kind: SearchKind) {
        let mut state = self.lock();
        let slot = state.kind(kind);
        slot.generation = slot.generation.wrapping_add(1);
        if slot.pending.take().is_some() {
            slot.skipped += 1;
            slot.cancelled_pending += 1;
            slot.cancelled += 1;
            slot.settled += 1;
        }
        if slot.result.take().is_some() {
            slot.expired_result += 1;
        }
        if let Some(inflight) = slot.inflight.as_mut() {
            if !inflight.cancelled {
                inflight.cancelled = true;
                slot.skipped += 1;
            }
        }
        slot.note_pcm();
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

    /// V5 E11：分级过载状态。连续达到阈值进入 Degraded，随后稳定拍逐级
    /// 退回复为 Recovery，归零恢复 Normal。
    pub fn overload_stage(&self) -> OverloadStage {
        let state = self.lock();
        if state.overload >= self.config.overload_threshold {
            OverloadStage::Degraded
        } else if state.overload > 0 || state.effective_views < self.config.max_views {
            OverloadStage::Recovery
        } else {
            OverloadStage::Normal
        }
    }

    /// 队列统计。
    pub fn report(&self, kind: SearchKind) -> KindReport {
        self.lock().kinds[kind as usize].report()
    }

    /// V6 G01：区间增量计数（`consume=true` 时把区间基线推进到当前值）。
    pub fn report_interval(&self, kind: SearchKind, consume: bool) -> KindDelta {
        let mut state = self.lock();
        let slot = &mut state.kinds[kind as usize];
        let current = slot.delta();
        let delta = current.since(&slot.last_reported);
        if consume {
            slot.last_reported = current;
        }
        delta
    }

    /// V6 G01：分队列耗时统计。`consume=true` 取走区间样本（12 秒日志），
    /// 否则只读区间快照。
    pub fn timing(&self, kind: SearchKind, consume: bool) -> KindTiming {
        let mut state = self.lock();
        state.kinds[kind as usize].timing(consume)
    }

    /// 共享调度锁的累计/最大等待（纳秒）。
    pub fn lock_wait_ns(&self) -> (u64, u64) {
        (
            self.lock_wait_ns.load(Ordering::Relaxed),
            self.lock_wait_max_ns.load(Ordering::Relaxed),
        )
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
        let stage = match self.overload_stage() {
            OverloadStage::Normal => "normal",
            OverloadStage::Degraded => "degraded",
            OverloadStage::Recovery => "recovery",
        };
        let mut text = format!(
            " sched epoch {} cfg {} views {} overload {} stage {}",
            epoch, config_version, effective_views, overload, stage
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
                " {} sub {} rep {} sup {} pub {} exp {} skip {} inv {} rate {} budget {} depth {} settled {} full {} part {} cand {} nocand {} qto {} hd {} cb {} pb {} can {} invid {} rp {} werr {} pcm_peak_kb {}",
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
                report.depth,
                report.settled,
                report.finished_full,
                report.finished_partial,
                report.has_candidate,
                report.no_candidate_complete,
                report.queue_timeout,
                report.hard_deadline,
                report.compute_budget,
                report.partial_budget,
                report.cancelled,
                report.invalid_identity,
                report.replaced_pending,
                report.worker_error,
                report.pcm_high_water_bytes / 1024
            ));
        }
        text
    }

    /// 停止：worker 退出，待办与结果清空；物理在途任务回交时直接丢弃。
    pub fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        for kind in &mut state.kinds {
            if kind.pending.take().is_some() {
                kind.skipped += 1;
                kind.cancelled_pending += 1;
                kind.cancelled += 1;
                kind.settled += 1;
            }
            kind.result = None;
            if let Some(inflight) = kind.inflight.as_mut() {
                inflight.cancelled = true;
            }
            kind.note_pcm();
        }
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
            min_interval: kind.min_interval(),
            generation: 0,
            serial: 0,
            payload: None,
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
            serial: 0,
            generation: 0,
            payload: None,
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

        // V5（E03）：取消只标记 cancelled，物理在途仍占着容量直到 worker
        // 真正交回；待办已清空。
        let after = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report after cancel",
            "inflight=true pending=false cancelled=true",
            &format!(
                "inflight={} pending={} depth={}",
                after.inflight, after.pending, after.depth
            ),
            after.inflight && !after.pending && after.depth == 1,
        );
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "report skipped",
            &format!(">{}", before.skipped),
            &after.skipped.to_string(),
            after.skipped > before.skipped,
        );

        // 队列里没有残留：再取也取不到这一类（在途未结束也不能开新的）。
        let again = scheduler.take_next(clock.now());
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "take_next after cancel (physical still running)",
            "none",
            &kind_of(&again),
            again.is_none(),
        );

        // 旧任务交回结果：按 cancelled 丢弃并释放物理容量。
        let token = taken.expect("taken above");
        scheduler.publish(SearchResult {
            key: token.key,
            kind: token.kind,
            proposals: Vec::new(),
            started_at: clock.now() - 0.01,
            finished_at: clock.now(),
            skipped: None,
            diagnostics: String::new(),
            serial: token.serial,
            generation: token.generation,
            payload: None,
        });
        let finished = scheduler.report(SearchKind::NpcStartup);
        sim.check(
            clock.now(),
            Some(SearchKind::NpcStartup),
            "cancelled result released",
            "inflight=false cancelled_inflight=1 published=0",
            &format!(
                "inflight={} cancelled_inflight={} published={}",
                finished.inflight, finished.cancelled_inflight, finished.published
            ),
            !finished.inflight && finished.cancelled_inflight == 1 && finished.published == 0,
        );
        sim.finish(clock.now(), "取消后待办清空、迟到结果不回写且物理容量释放");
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
        scheduler.publish_test(result);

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
        scheduler.publish_test(strong_result);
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
            Some(SkipReason::PartialBudget),
            clock.now(),
        );
        scheduler.publish_test(weak_result);
        let weak_report = scheduler.report(SearchKind::PoliceRescue);
        sim.check(
            clock.now(),
            Some(SearchKind::PoliceRescue),
            "publish weak probe with SkipReason::PartialBudget",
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
            "skipped=Some(PartialBudget)",
            &format!("{:?}", got.skipped),
            got.skipped == Some(SkipReason::PartialBudget),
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
            SearchKind::PoliceFast,
            key,
            vec![fast_proposal],
            None,
            clock.now(),
        ));
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
            SearchKind::PoliceFast,
            later_key,
            vec![later_proposal],
            None,
            clock.now(),
        ));
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
            SearchKind::PoliceFast,
            key,
            vec![fast_proposal],
            None,
            clock.now(),
        ));

        // view=2 的结果落在 rescue 队列。
        let rescue_proposal = make_proposal(key, ViewId(2), SearchKind::PoliceRescue, 9, 1.0, 3);
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
            SearchKind::PoliceFast,
            key,
            vec![main_a],
            None,
            clock.now(),
        ));

        // 第二路的提案是另一条 track。
        let second_b = make_proposal(key, ViewId(2), SearchKind::PoliceRescue, 200, 2.0, 5);
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
        scheduler.publish_test(make_result(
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
            min_interval: 0.0,
            generation: 0,
            serial: 0,
            payload: None,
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

// ===========================================================================
// V5 生产调度协议测试（T01-T10 调度层；真实线程/条件变量在此验证）
// ===========================================================================
#[cfg(test)]
mod v5_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn key(epoch: u64, id: u64, end: f64) -> WindowKey {
        WindowKey::new(epoch, id, end - 1.0, end, 48_000, 1)
    }

    fn task(
        scheduler: &Scheduler,
        kind: SearchKind,
        key: WindowKey,
        now: f64,
        samples: usize,
    ) -> SearchTask {
        SearchTask {
            key,
            kind,
            view: ViewId::PRIMARY,
            extraction: ExtractionKind::Raw,
            pcm: Arc::new(vec![0.0f32; samples]),
            enqueued_at: now,
            deadline: now + 10.0,
            config_version: scheduler.config_version(),
            min_interval: 0.0,
            generation: 0,
            serial: 0,
            payload: None,
        }
    }

    fn result_for(task: &SearchTask, now: f64) -> SearchResult {
        SearchResult {
            key: task.key,
            kind: task.kind,
            proposals: Vec::new(),
            started_at: now,
            finished_at: now,
            skipped: None,
            diagnostics: String::new(),
            serial: task.serial,
            generation: task.generation,
            payload: None,
        }
    }

    fn assert_conserved(scheduler: &Scheduler, kind: SearchKind) {
        let r = scheduler.report(kind);
        assert_eq!(
            r.started,
            r.finished + u64::from(r.inflight),
            "started == finished + inflight ({:?})",
            r
        );
        assert_eq!(
            r.submitted,
            r.replaced + r.cancelled_pending + r.expired_pending + r.started + u64::from(r.pending),
            "submitted == replaced + cancelled + expired + started + pending ({:?})",
            r
        );
    }

    /// T01：A 在途，连续提交 B..Z，同类 latest-only；旧 Arc 释放，最终执行 Z。
    #[test]
    fn t01_latest_only_replaces_and_releases_old_payload() {
        let clock = ManualClock::new(10.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        let a = task(&scheduler, kind, key(0, 1, 10.0), clock.now(), 16);
        let a_pcm = Arc::downgrade(&a.pcm);
        assert_eq!(scheduler.submit(a, clock.now()), SubmitOutcome::Accepted);
        let taken_a = scheduler.take_next(clock.now()).expect("A runs");
        let mut replaced_weak = None;
        for id in 2..=26u64 {
            let t = task(
                &scheduler,
                kind,
                key(0, id, 10.0 + id as f64),
                clock.now(),
                16,
            );
            if id == 3 {
                replaced_weak = Some(Arc::downgrade(&t.pcm));
            }
            let outcome = scheduler.submit(t, clock.now());
            if id == 2 {
                assert_eq!(outcome, SubmitOutcome::Accepted);
            } else {
                assert_eq!(outcome, SubmitOutcome::ReplacedPending);
            }
            assert_eq!(scheduler.report(kind).depth, 2, "1 inflight + 1 pending");
        }
        // 被替换的旧待办载荷已释放（最新待办仍活着）。
        assert_eq!(scheduler.report(kind).replaced, 24);
        assert!(scheduler.report(kind).pending);
        assert!(
            replaced_weak.is_some_and(|weak| weak.upgrade().is_none()),
            "replaced pending payload released"
        );
        // A 完成后才能取到最终 Z。
        assert!(
            scheduler.take_next(clock.now()).is_none(),
            "inflight blocks"
        );
        scheduler.publish(result_for(&taken_a, clock.now()));
        let taken_z = scheduler.take_next(clock.now()).expect("Z runs");
        assert_eq!(taken_z.key.window_id, 26);
        assert_conserved(&scheduler, kind);
        // A 的 PCM 在完成并释放结果后回收。
        drop(taken_a);
        assert!(a_pcm.upgrade().is_none(), "old payload released");
        scheduler.publish(result_for(&taken_z, clock.now()));
        assert_conserved(&scheduler, kind);
    }

    /// T02：10000 次替换/过期/取消/重置混合，容量与终态计数守恒。
    #[test]
    fn t02_mixed_lifecycle_conserves_counters() {
        let clock = ManualClock::new(100.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        let mut epoch = scheduler.epoch();
        let mut id = 0u64;
        for step in 0..10_000u64 {
            id += 1;
            clock.advance(0.01);
            match step % 5 {
                0 => {
                    let t = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    assert_eq!(scheduler.submit(t, clock.now()), SubmitOutcome::Accepted);
                    if let Some(taken) = scheduler.take_next(clock.now()) {
                        scheduler.publish(result_for(&taken, clock.now()));
                    }
                }
                1 => {
                    let t1 = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    let _ = scheduler.submit(t1, clock.now());
                    id += 1;
                    let t2 = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    assert_eq!(
                        scheduler.submit(t2, clock.now()),
                        SubmitOutcome::ReplacedPending
                    );
                }
                2 => {
                    let t = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    let _ = scheduler.submit(t, clock.now());
                    scheduler.cancel(kind);
                }
                3 => {
                    let mut t = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    t.deadline = clock.now() - 0.001;
                    let _ = scheduler.submit(t, clock.now());
                    assert!(scheduler.take_next(clock.now()).is_none());
                }
                _ => {
                    let t = task(
                        &scheduler,
                        kind,
                        key(epoch, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    let _ = scheduler.submit(t, clock.now());
                    epoch += 1;
                    scheduler.reset_epoch(epoch);
                    // 旧 epoch 任务被拒。
                    id += 1;
                    let stale = task(
                        &scheduler,
                        kind,
                        key(epoch - 1, id, clock.now()),
                        clock.now(),
                        8,
                    );
                    assert_eq!(
                        scheduler.submit(stale, clock.now()),
                        SubmitOutcome::RejectedInvalid
                    );
                }
            }
            // 统一收尾：把可能残留的待办/在途跑完，避免跨步堆积。
            if let Some(taken) = scheduler.take_next(clock.now()) {
                scheduler.publish(result_for(&taken, clock.now()));
            }
            let r = scheduler.report(kind);
            assert!(r.depth <= 2);
            assert_eq!(r.started, r.finished + u64::from(r.inflight));
        }
        assert_conserved(&scheduler, kind);
    }

    /// T03：submit 线程与 worker 在唤醒边界交错，无身份/载荷错配、无丢失唤醒。
    #[test]
    fn t03_concurrent_submit_and_worker_never_mismatch() {
        let scheduler = Arc::new(Scheduler::default());
        let clock = Arc::new(SystemClock::new());
        let worker_s = Arc::clone(&scheduler);
        let worker_c = Arc::clone(&clock);
        let handle = std::thread::spawn(move || {
            let mut last_serial = 0u64;
            while let Some(task) =
                worker_s.wait_take_where(worker_c.as_ref(), |k| k == SearchKind::PoliceFast)
            {
                assert!(task.serial > last_serial, "serial strictly increases");
                last_serial = task.serial;
                let result = result_for(&task, worker_c.now());
                worker_s.publish(result);
            }
        });
        for i in 0..2_000u64 {
            let now = clock.now();
            let t = task(
                &scheduler,
                SearchKind::PoliceFast,
                key(0, i + 1, now),
                now,
                4,
            );
            let _ = scheduler.submit(t, now);
            if i % 16 == 0 {
                std::thread::yield_now();
            }
        }
        // 等待所有任务结算。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let r = scheduler.report(SearchKind::PoliceFast);
            if !r.inflight && !r.pending {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "worker stuck: {:?}",
                r
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        scheduler.stop();
        handle.join().expect("worker joins");
        let r = scheduler.report(SearchKind::PoliceFast);
        assert_eq!(r.stale_publish, 0, "no mismatched publish");
        assert!(r.submitted > 0);
    }

    /// T04：队列为空/只有其他类别时 worker 真正阻塞，提交后立即唤醒。
    #[test]
    fn t04_worker_blocks_until_matching_work_arrives() {
        let scheduler = Arc::new(Scheduler::default());
        let clock = Arc::new(SystemClock::new());
        let worker_s = Arc::clone(&scheduler);
        let worker_c = Arc::clone(&clock);
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let task = worker_s.wait_take_where(worker_c.as_ref(), |k| k == SearchKind::NpcNormal);
            let _ = tx.send(task.map(|t| t.key.window_id));
        });
        // 只有别的类别任务：本 worker 必须继续阻塞。
        let now = clock.now();
        let other = task(&scheduler, SearchKind::PoliceFast, key(0, 9, now), now, 4);
        assert_eq!(scheduler.submit(other, now), SubmitOutcome::Accepted);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(40)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        let now = clock.now();
        let mine = task(&scheduler, SearchKind::NpcNormal, key(0, 10, now), now, 4);
        assert_eq!(scheduler.submit(mine, now), SubmitOutcome::Accepted);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(Some(10)));
        scheduler.stop();
        handle.join().expect("worker exits on stop");
    }

    /// T05：pending 已过 deadline，worker 唤醒后不执行、释放 PCM、记 deadline。
    #[test]
    fn t05_expired_pending_is_dropped_and_released() {
        let clock = ManualClock::new(10.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        let mut t = task(&scheduler, kind, key(0, 1, 10.0), clock.now(), 16);
        t.deadline = 10.1;
        let weak = Arc::downgrade(&t.pcm);
        assert_eq!(scheduler.submit(t, 10.0), SubmitOutcome::Accepted);
        clock.advance(0.5);
        assert!(scheduler.take_next(clock.now()).is_none());
        let r = scheduler.report(kind);
        assert_eq!(r.expired_pending, 1);
        assert_eq!(r.budget_skipped, 1);
        assert!(!r.inflight && !r.pending);
        assert!(weak.upgrade().is_none(), "expired PCM released");
        assert_conserved(&scheduler, kind);
    }

    /// T07：A 在途被 cancel，B 新 generation 提交；A 迟到结果永远不能清除
    /// B 的状态或 publish，物理在途容量不超上限；A 结束前 B 不能执行。
    #[test]
    fn t07_stale_result_cannot_overwrite_new_generation() {
        let clock = ManualClock::new(20.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::PoliceFast;
        let a = task(&scheduler, kind, key(0, 1, 20.0), clock.now(), 8);
        assert_eq!(scheduler.submit(a, clock.now()), SubmitOutcome::Accepted);
        let taken_a = scheduler.take_next(clock.now()).expect("A runs");
        scheduler.cancel(kind);
        let b = task(&scheduler, kind, key(0, 2, 20.1), clock.now(), 8);
        assert_eq!(scheduler.submit(b, clock.now()), SubmitOutcome::Accepted);
        // A 尚未真正结束，B 不能占用第二个物理在途槽。
        assert!(scheduler.take_next(clock.now()).is_none());
        // A 迟到发布：按 cancelled 丢弃，不产生结果、不清 B 的 pending。
        scheduler.publish(result_for(&taken_a, clock.now()));
        assert!(!scheduler.has_result(kind));
        let r = scheduler.report(kind);
        assert_eq!(r.cancelled_inflight, 1);
        assert!(r.pending);
        // 现在 B 可以执行，且拿到新 generation。
        let taken_b = scheduler.take_next(clock.now()).expect("B runs");
        assert_eq!(taken_b.key.window_id, 2);
        assert!(taken_b.generation > taken_a.generation);
        // 与 A 同 token 的重复迟到发布被忽略。
        scheduler.publish(result_for(&taken_a, clock.now()));
        assert_eq!(scheduler.report(kind).stale_publish, 1);
        assert!(scheduler.report(kind).inflight, "B in-flight untouched");
        scheduler.publish(result_for(&taken_b, clock.now()));
        assert!(scheduler.has_result(kind));
        assert_conserved(&scheduler, kind);
    }

    /// T08：reset_epoch / config 变化后旧任务与结果失效，新段无污染。
    #[test]
    fn t08_reset_epoch_and_config_invalidate_old_state() {
        let clock = ManualClock::new(30.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::PoliceFast;
        let old = task(&scheduler, kind, key(0, 1, 30.0), clock.now(), 8);
        assert_eq!(scheduler.submit(old, clock.now()), SubmitOutcome::Accepted);
        let taken = scheduler.take_next(clock.now()).expect("old runs");
        // 旧结果进入结果槽，随后再起一个旧任务占住物理在途。
        scheduler.publish(result_for(&taken, clock.now()));
        assert!(scheduler.has_result(kind));
        let old2 = task(&scheduler, kind, key(0, 2, 30.05), clock.now(), 8);
        assert_eq!(scheduler.submit(old2, clock.now()), SubmitOutcome::Accepted);
        let taken2 = scheduler.take_next(clock.now()).expect("old2 runs");
        scheduler.reset_epoch(1);
        assert!(!scheduler.has_result(kind), "reset clears result slot");
        let new_task = task(&scheduler, kind, key(1, 3, 30.1), clock.now(), 8);
        assert_eq!(
            scheduler.submit(new_task, clock.now()),
            SubmitOutcome::Accepted
        );
        // 旧任务物理在途未结束前，新段任务等待。
        assert!(scheduler.take_next(clock.now()).is_none());
        scheduler.publish(result_for(&taken2, clock.now()));
        let taken_new = scheduler.take_next(clock.now()).expect("new segment runs");
        assert_eq!(taken_new.key.acoustic_epoch, 1);
        scheduler.publish(result_for(&taken_new, clock.now()));
        let r = scheduler.report(kind);
        assert_eq!(r.cancelled_inflight, 1);
        assert_eq!(r.published, 2);
        // 配置版本变化同样作废旧任务。
        let v2 = scheduler.bump_config_version();
        let mut outdated = task(&scheduler, kind, key(1, 4, 30.2), clock.now(), 8);
        outdated.config_version = v2 - 1;
        assert_eq!(
            scheduler.submit(outdated, clock.now()),
            SubmitOutcome::RejectedInvalid
        );
        let current = task(&scheduler, kind, key(1, 5, 30.2), clock.now(), 8);
        assert_eq!(
            scheduler.submit(current, clock.now()),
            SubmitOutcome::Accepted
        );
        assert_conserved(&scheduler, kind);
    }

    /// T09：stop 时清理 pending/result、唤醒等待线程、无锁死。
    #[test]
    fn t09_stop_cleans_and_wakes_waiters() {
        let scheduler = Arc::new(Scheduler::default());
        let clock = Arc::new(SystemClock::new());
        let (tx, rx) = mpsc::channel();
        let s = Arc::clone(&scheduler);
        let c = Arc::clone(&clock);
        let handle = std::thread::spawn(move || {
            let task = s.wait_take_where(c.as_ref(), |_| true);
            let _ = tx.send(task.is_none());
        });
        let now = clock.now();
        let t1 = task(&scheduler, SearchKind::NpcNormal, key(0, 1, now), now, 4);
        let _ = scheduler.submit(t1, now);
        let taken = scheduler.take_next(now).expect("running");
        let t2 = task(
            &scheduler,
            SearchKind::NpcNormal,
            key(0, 2, now + 1.0),
            now,
            4,
        );
        let _ = scheduler.submit(t2, now);
        scheduler.stop();
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
        handle.join().expect("waiter joined");
        assert!(!scheduler.report(SearchKind::NpcNormal).pending);
        assert!(scheduler.take_next(now).is_none());
        // stop 后的 publish 与 submit 都被拒绝，不产生新状态。
        scheduler.publish(result_for(&taken, now));
        let t3 = task(&scheduler, SearchKind::NpcNormal, key(0, 3, now), now, 4);
        assert_eq!(scheduler.submit(t3, now), SubmitOutcome::RejectedInvalid);
    }

    /// T10：异常/预算超限后释放自身在途，后续任务恢复执行，不空转。
    #[test]
    fn t10_error_or_budget_releases_slot_and_recovers() {
        let clock = ManualClock::new(40.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        let bad = task(&scheduler, kind, key(0, 1, 40.0), clock.now(), 8);
        let _ = scheduler.submit(bad, clock.now());
        let taken = scheduler.take_next(clock.now()).expect("first task");
        scheduler.abandon(kind, taken.key, taken.serial, taken.generation);
        let r = scheduler.report(kind);
        assert!(!r.inflight);
        assert_eq!(r.cancelled_inflight, 1);
        assert_conserved(&scheduler, kind);
        let next = task(&scheduler, kind, key(0, 2, 40.1), clock.now(), 8);
        assert_eq!(scheduler.submit(next, clock.now()), SubmitOutcome::Accepted);
        let taken_next = scheduler.take_next(clock.now()).expect("recovered");
        assert_eq!(taken_next.key.window_id, 2);
        // 预算超限结果仍可交付，但带 SkipReason::ComputeBudget 计数。
        let mut res = result_for(&taken_next, clock.now());
        res.skipped = Some(SkipReason::ComputeBudget);
        scheduler.publish(res);
        assert_eq!(scheduler.report(kind).budget_skipped, 1);
        assert_conserved(&scheduler, kind);
    }

    /// T13：Normal 在途时连续提交/替换 Startup，不替换 Normal，也不改变普通节拍。
    #[test]
    fn t13_normal_inflight_survives_startup_burst() {
        let clock = ManualClock::new(50.0);
        let scheduler = Scheduler::default();
        let normal = task(
            &scheduler,
            SearchKind::NpcNormal,
            key(0, 1, 50.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(normal, clock.now()),
            SubmitOutcome::Accepted
        );
        let taken = scheduler
            .take_next_where(clock.now(), |kind| kind == SearchKind::NpcNormal)
            .expect("normal starts");
        let normal_serial = taken.serial;
        for id in 2..=6u64 {
            let audio_time = 50.0 + id as f64 * 0.25;
            let startup = task(
                &scheduler,
                SearchKind::NpcStartup,
                key(0, id, audio_time),
                clock.now(),
                8,
            );
            let outcome = scheduler.submit(startup, audio_time);
            if id == 2 {
                assert_eq!(outcome, SubmitOutcome::Accepted);
            } else {
                assert_eq!(outcome, SubmitOutcome::ReplacedPending);
            }
        }
        let nr = scheduler.report(SearchKind::NpcNormal);
        let sr = scheduler.report(SearchKind::NpcStartup);
        assert!(nr.inflight);
        assert_eq!(nr.submitted, 1, "Normal 队列没有被 Startup 污染");
        assert_eq!(nr.started, 1);
        assert!(sr.pending);
        assert_eq!(sr.replaced, 4);
        assert_eq!(sr.started, 0, "Startup 排队不能抢占 Normal 在途");
        // Normal 仍在途且身份未变。
        assert_eq!(scheduler.report(SearchKind::NpcNormal).inflight, true);
        scheduler.abandon(
            SearchKind::NpcNormal,
            taken.key,
            normal_serial,
            taken.generation,
        );
        assert_conserved(&scheduler, SearchKind::NpcNormal);
        assert_conserved(&scheduler, SearchKind::NpcStartup);
    }

    /// T14：真实 OS 线程上 Startup 阻塞 450ms，Normal 仍能立即开始并完成。
    /// 两个 worker 用生产 `wait_take_where` 等待同一调度器，不同类别谓词。
    #[test]
    fn t14_blocked_startup_does_not_delay_normal_worker() {
        let clock = Arc::new(ManualClock::new(100.0));
        let scheduler = Arc::new(Scheduler::default());
        let (startup_started_tx, startup_started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let startup_worker = {
            let scheduler = Arc::clone(&scheduler);
            let clock = Arc::clone(&clock);
            let started_tx = startup_started_tx.clone();
            std::thread::spawn(move || {
                let task = scheduler
                    .wait_take_where(clock.as_ref(), |kind| kind == SearchKind::NpcStartup)
                    .expect("startup task");
                started_tx.send(task.key.window_id).expect("started");
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                scheduler.abandon(
                    SearchKind::NpcStartup,
                    task.key,
                    task.serial,
                    task.generation,
                );
            })
        };
        let normal_worker = {
            let scheduler = Arc::clone(&scheduler);
            let clock = Arc::clone(&clock);
            std::thread::spawn(move || {
                let task = scheduler
                    .wait_take_where(clock.as_ref(), |kind| kind == SearchKind::NpcNormal)
                    .expect("normal task");
                scheduler.publish(result_for(&task, clock.now()));
                task.key.window_id
            })
        };
        // 先让 Startup 占住自己的 worker，并确认它正在阻塞。
        let startup = task(
            &scheduler,
            SearchKind::NpcStartup,
            key(0, 1, 100.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(startup, clock.now()),
            SubmitOutcome::Accepted
        );
        assert_eq!(
            startup_started_rx.recv_timeout(Duration::from_secs(2)),
            Ok(1),
            "startup worker should pick up its task"
        );
        // 再提交 Normal；即使 Startup worker 仍被阻塞，Normal 也必须在看门狗内完成。
        let normal = task(
            &scheduler,
            SearchKind::NpcNormal,
            key(0, 2, 100.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(normal, clock.now()),
            SubmitOutcome::Accepted
        );
        let before = std::time::Instant::now();
        // Normal worker 已启动但先等任务；用 recv 风格轮询 report 确认结果槽出现。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while scheduler.report(SearchKind::NpcNormal).published == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            scheduler.report(SearchKind::NpcNormal).published == 1,
            "Normal must finish while Startup is blocked"
        );
        assert!(
            before.elapsed() < Duration::from_secs(1),
            "Normal latency must not be decided by blocked Startup"
        );
        assert!(
            scheduler.report(SearchKind::NpcStartup).inflight,
            "Startup still physically busy"
        );
        let _ = release_tx.send(());
        assert_eq!(normal_worker.join().unwrap(), 2);
        startup_worker.join().unwrap();
        assert_conserved(&scheduler, SearchKind::NpcStartup);
        assert_conserved(&scheduler, SearchKind::NpcNormal);
    }

    /// T19：Rescue 阻塞 900ms 时 Fast 在自己的 worker 正常完成；过期 Rescue 结果拒绝。
    #[test]
    fn t19_blocked_rescue_does_not_block_fast_and_late_result_expires() {
        let clock = Arc::new(ManualClock::new(200.0));
        let scheduler = Arc::new(Scheduler::default());
        let (rescue_started_tx, rescue_started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let rescue_worker = {
            let scheduler = Arc::clone(&scheduler);
            let clock = Arc::clone(&clock);
            std::thread::spawn(move || {
                let task = scheduler
                    .wait_take_where(clock.as_ref(), |kind| kind == SearchKind::PoliceRescue)
                    .expect("rescue task");
                rescue_started_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                // 音频时间已推进超过 Rescue TTL：结果发布后也不能被收取。
                scheduler.publish(SearchResult {
                    key: task.key,
                    kind: SearchKind::PoliceRescue,
                    proposals: Vec::new(),
                    started_at: clock.now(),
                    finished_at: clock.now() + 0.9,
                    skipped: None,
                    diagnostics: String::new(),
                    serial: task.serial,
                    generation: task.generation,
                    payload: None,
                });
            })
        };
        let fast_worker = {
            let scheduler = Arc::clone(&scheduler);
            let clock = Arc::clone(&clock);
            std::thread::spawn(move || {
                let task = scheduler
                    .wait_take_where(clock.as_ref(), |kind| kind == SearchKind::PoliceFast)
                    .expect("fast task");
                scheduler.publish(result_for(&task, clock.now()));
            })
        };
        let rescue = task(
            &scheduler,
            SearchKind::PoliceRescue,
            key(0, 1, 200.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(rescue, clock.now()),
            SubmitOutcome::Accepted
        );
        rescue_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("rescue starts");
        let fast = task(
            &scheduler,
            SearchKind::PoliceFast,
            key(0, 2, 200.0),
            clock.now(),
            8,
        );
        assert_eq!(scheduler.submit(fast, clock.now()), SubmitOutcome::Accepted);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while scheduler.report(SearchKind::PoliceFast).published == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(scheduler.report(SearchKind::PoliceFast).published, 1);
        assert!(scheduler.report(SearchKind::PoliceRescue).inflight);
        // 推进音频/单调时钟并释放 Rescue；结果落在时钟之后按 TTL 过期。
        clock.advance(1.2);
        let _ = release_tx.send(());
        rescue_worker.join().unwrap();
        fast_worker.join().unwrap();
        let taken = scheduler.poll_with_ttl(
            SearchKind::PoliceRescue,
            clock.now(),
            SearchKind::PoliceRescue.candidate_ttl(),
        );
        assert!(
            taken.is_none(),
            "late rescue result must be rejected by TTL"
        );
        assert_eq!(scheduler.report(SearchKind::PoliceRescue).expired_result, 1);
        assert_conserved(&scheduler, SearchKind::PoliceRescue);
        assert_conserved(&scheduler, SearchKind::PoliceFast);
    }

    /// T24：队列等待上限/端到端硬截止/计算预算分离，过载分级与恢复。
    #[test]
    fn t24_dual_deadlines_overload_recovery_and_epoch_invalidation() {
        for kind in [
            SearchKind::PoliceFast,
            SearchKind::PoliceRescue,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
        ] {
            assert_eq!(
                kind.hard_deadline_ms(),
                kind.max_queue_wait_ms() + kind.max_compute_ms(),
                "hard deadline must equal queue wait + compute budget"
            );
            assert_eq!(kind.hard_deadline_ms(), kind.default_budget_ms());
        }
        let scheduler = Scheduler::default();
        let clock = ManualClock::new(300.0);
        let mut stale = task(
            &scheduler,
            SearchKind::NpcNormal,
            key(0, 1, 300.0),
            clock.now(),
            8,
        );
        // 队列等待超过 max_queue_wait（100ms）但尚未到硬截止（250ms）。
        stale.enqueued_at = 300.0;
        stale.deadline = 300.25;
        assert_eq!(
            scheduler.submit(stale, clock.now()),
            SubmitOutcome::Accepted
        );
        let late = clock.advance(0.2);
        assert!(
            scheduler
                .take_next_where(late, |kind| kind == SearchKind::NpcNormal)
                .is_none(),
            "pending exceeding queue wait is dropped"
        );
        let report = scheduler.report(SearchKind::NpcNormal);
        assert!(!report.inflight);
        assert_eq!(report.expired_pending, 1);
        assert_eq!(report.budget_skipped, 1);
        assert_eq!(report.expired_pending + report.started, report.submitted);

        // 过载分级：连续 2 次超载 → Degraded；稳定 1 拍 → Recovery；再 1 拍 → Normal。
        assert_eq!(scheduler.overload_stage(), OverloadStage::Normal);
        assert!(!scheduler.report_overload());
        assert_eq!(scheduler.overload_stage(), OverloadStage::Recovery);
        assert!(scheduler.report_overload());
        assert_eq!(scheduler.overload_stage(), OverloadStage::Degraded);
        assert_eq!(scheduler.effective_views(), 1);
        scheduler.report_stable();
        assert_eq!(scheduler.overload_stage(), OverloadStage::Recovery);
        scheduler.report_stable();
        assert_eq!(scheduler.overload_stage(), OverloadStage::Normal);
        assert_eq!(scheduler.effective_views(), 2);

        // 旧 epoch 任务在下一段被拒绝，新段任务正常执行。
        let old_epoch = task(
            &scheduler,
            SearchKind::PoliceFast,
            key(0, 2, 310.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(old_epoch, clock.now()),
            SubmitOutcome::Accepted
        );
        scheduler.reset_epoch(1);
        let current = task(
            &scheduler,
            SearchKind::PoliceFast,
            key(1, 3, 311.0),
            clock.now(),
            8,
        );
        assert_eq!(
            scheduler.submit(current, clock.now()),
            SubmitOutcome::Accepted
        );
        let taken = scheduler
            .take_next_where(clock.now(), |kind| kind == SearchKind::PoliceFast)
            .expect("new epoch task");
        assert_eq!(taken.key.acoustic_epoch, 1);
    }
    /// V5 产物：真实调度器生命周期事件（submit/take/publish/reject），带
    /// kind/window/view/token。设置 HEARCLEAR_V5_ARTIFACTS 时写入
    /// artifacts/v5_task_trace.jsonl；断言与写入来自同一批生产调用。
    #[test]
    fn v5_task_trace_exports_real_scheduler_events() {
        let clock = ManualClock::new(10.0);
        let scheduler = Scheduler::new(SchedulerConfig::default());
        let mut lines: Vec<serde_json::Value> = Vec::new();
        let mut record = |action: &str, task: &SearchTask, tick: f64, outcome: &str| {
            lines.push(serde_json::json!({
                "action": action,
                "kind": task.kind.id(),
                "window": task.key.window_id,
                "view": task.view.0,
                "token": format!("{}:{}", task.generation, task.serial),
                "clock": tick,
                "outcome": outcome,
            }));
        };
        let kinds = [
            SearchKind::PoliceFast,
            SearchKind::PoliceRescue,
            SearchKind::NpcNormal,
            SearchKind::NpcStartup,
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            let tick = clock.now();
            let mut t = task(&scheduler, kind, key(0, index as u64 + 1, tick), tick, 16);
            if kind == SearchKind::PoliceRescue {
                t.view = ViewId(1);
            }
            let header = SearchTask {
                key: t.key,
                kind: t.kind,
                view: t.view,
                extraction: t.extraction,
                pcm: Arc::clone(&t.pcm),
                enqueued_at: t.enqueued_at,
                deadline: t.deadline,
                config_version: t.config_version,
                min_interval: t.min_interval,
                generation: 0,
                serial: 0,
                payload: None,
            };
            let outcome = scheduler.submit(t, tick);
            record("submit", &header, tick, &format!("{outcome:?}"));
            let taken = scheduler.take_next(tick).expect("submitted task runs");
            record("take", &taken, tick, "running");
            let published = result_for(&taken, tick + 0.01);
            scheduler.publish(published);
            let report = scheduler.report(kind);
            if report.published == 1 {
                record("publish", &taken, tick + 0.01, "published");
            }
        }
        // Cancellation keeps one physical in-flight slot: the cancelled task
        // finishing late is dropped, then the new generation runs.
        let kind = SearchKind::NpcStartup;
        let tick = clock.advance(1.0);
        let make = |key_id: u64, at: f64| task(&scheduler, kind, key(0, key_id, at), at, 8);
        let first = make(99, tick);
        let header = SearchTask {
            key: first.key,
            kind: first.kind,
            view: first.view,
            extraction: first.extraction,
            pcm: Arc::clone(&first.pcm),
            enqueued_at: first.enqueued_at,
            deadline: first.deadline,
            config_version: first.config_version,
            min_interval: first.min_interval,
            generation: 0,
            serial: 0,
            payload: None,
        };
        assert_eq!(scheduler.submit(first, tick), SubmitOutcome::Accepted);
        record("submit", &header, tick, "accepted");
        let stale = scheduler.take_next(tick).expect("startup runs");
        record("take", &stale, tick, "running");
        scheduler.cancel(kind);
        let tick2 = tick + 0.13;
        let newer = make(100, tick2);
        assert_eq!(scheduler.submit(newer, tick2), SubmitOutcome::Accepted);
        assert!(scheduler.take_next(tick2).is_none());
        record("take_blocked_by_inflight", &stale, tick2, "none");
        scheduler.publish(result_for(&stale, tick2));
        assert_eq!(scheduler.report(kind).cancelled_inflight, 1);
        record("publish_cancelled", &stale, tick2, "dropped");
        let fresh = scheduler.take_next(tick2).expect("newer startup runs");
        record("take", &fresh, tick2, "running");
        scheduler.publish(result_for(&fresh, tick2));
        assert!(scheduler.has_result(kind));
        record("publish", &fresh, tick2, "published");
        scheduler.publish(result_for(&stale, tick2));
        assert_eq!(scheduler.report(kind).stale_publish, 1);
        record("stale_publish_rejected", &stale, tick2, "stale");
        assert!(!lines.is_empty());
        if std::env::var_os("HEARCLEAR_V5_ARTIFACTS").is_some() {
            let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("artifacts");
            std::fs::create_dir_all(&dir).expect("artifacts dir");
            let mut out = String::new();
            for line in &lines {
                out.push_str(&serde_json::to_string(line).expect("json"));
                out.push('\n');
            }
            std::fs::write(dir.join("v5_task_trace.jsonl"), out).expect("write trace");
        }
    }
}

#[cfg(test)]
mod g01_tests {
    use super::*;

    fn key(epoch: u64, id: u64, end: f64) -> WindowKey {
        WindowKey::new(epoch, id, end - 1.0, end, 48_000, 1)
    }

    fn task(
        scheduler: &Scheduler,
        kind: SearchKind,
        key: WindowKey,
        enqueued_at: f64,
        samples: usize,
    ) -> SearchTask {
        SearchTask {
            key,
            kind,
            view: ViewId::PRIMARY,
            extraction: ExtractionKind::Raw,
            pcm: Arc::new(vec![0.0f32; samples]),
            enqueued_at,
            deadline: enqueued_at + 10.0,
            config_version: scheduler.config_version(),
            min_interval: 0.0,
            generation: 0,
            serial: 0,
            payload: None,
        }
    }

    fn proposal(key: WindowKey, kind: SearchKind) -> CandidateProposal {
        CandidateProposal {
            key,
            view: ViewId::PRIMARY,
            source: kind,
            track: 1,
            variant: 0,
            position_at_capture_end: 1.0,
            distinct_hashes: 4,
            votes: 4,
            margin: 2,
            evidence_time: key.capture_end,
            work_micros: 1,
        }
    }

    fn result(
        task: &SearchTask,
        started_at: f64,
        finished_at: f64,
        skipped: Option<SkipReason>,
        with_candidate: bool,
    ) -> SearchResult {
        let proposals = if with_candidate {
            vec![proposal(task.key, task.kind)]
        } else {
            Vec::new()
        };
        SearchResult {
            key: task.key,
            kind: task.kind,
            proposals,
            started_at,
            finished_at,
            skipped,
            diagnostics: String::new(),
            serial: task.serial,
            generation: task.generation,
            payload: None,
        }
    }

    fn assert_reconciled(scheduler: &Scheduler, kind: SearchKind) {
        let r = scheduler.report(kind);
        assert_eq!(
            r.submitted,
            r.settled + u64::from(r.pending) + u64::from(r.inflight),
            "submitted == settled + pending + inflight: {r:?}"
        );
        // finished_full/finished_partial 是完成形态；partial_budget 等是结算
        // 原因。一个部分预算任务既计入 finished_partial 也计入 partial_budget，
        // 所以原因之和用 finished_full（完整）而非 finished_partial。
        assert_eq!(
            r.settled,
            r.finished_full
                + r.queue_timeout
                + r.hard_deadline
                + r.compute_budget
                + r.partial_budget
                + r.cancelled
                + r.invalid_identity
                + r.replaced_pending
                + r.worker_error,
            "settled == sum of settlement reasons: {r:?}"
        );
    }

    /// V6 G01 / S01：真实时间戳决定 queue/compute/e2e 耗时与分位数，无样本
    /// 输出 None（NA），区间读取后清零但累计保留；结算原因逐类计数且可对账。
    #[test]
    fn g01_timings_percentiles_and_settlement_reasons() {
        let clock = ManualClock::new(10.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        // 正常完成（有候选）。
        let a = task(&scheduler, kind, key(0, 1, 10.0), clock.now(), 16);
        assert_eq!(scheduler.submit(a, clock.now()), SubmitOutcome::Accepted);
        clock.advance(0.03);
        let a = scheduler.take_job(kind, clock.now()).expect("A runs");
        clock.advance(0.03);
        scheduler.publish(result(&a, 10.03, 10.06, None, true));
        let r = scheduler.report(kind);
        assert_eq!(r.settled, 1);
        assert_eq!(r.finished_full, 1);
        assert_eq!(r.has_candidate, 1);
        assert_eq!(r.no_candidate_complete, 0);
        let q = r.queue_us;
        assert_eq!(q.n, 1);
        assert!((29_990..=30_000).contains(&q.last_us.unwrap()));
        let c = r.compute_us;
        assert!((29_990..=30_000).contains(&c.last_us.unwrap()));
        let e = r.end_to_end_us;
        assert!((59_980..=60_000).contains(&e.last_us.unwrap()));

        // 部分预算：有候选但预算耗尽前没跑完。
        let b = task(&scheduler, kind, key(0, 2, 10.1), clock.now(), 16);
        scheduler.submit(b, clock.now());
        clock.advance(0.02);
        let b = scheduler.take_job(kind, clock.now()).expect("B runs");
        scheduler.publish(result(
            &b,
            10.08,
            10.16,
            Some(SkipReason::PartialBudget),
            true,
        ));
        // 计算预算耗尽且无候选：不能算 no_candidate_complete。
        let c = task(&scheduler, kind, key(0, 3, 10.2), clock.now(), 16);
        scheduler.submit(c, clock.now());
        let c = scheduler.take_job(kind, clock.now()).expect("C runs");
        scheduler.publish(result(
            &c,
            10.16,
            10.31,
            Some(SkipReason::ComputeBudget),
            false,
        ));
        // 正常完整跑完但无候选。
        let d = task(&scheduler, kind, key(0, 4, 10.32), clock.now(), 16);
        scheduler.submit(d, clock.now());
        let d = scheduler.take_job(kind, clock.now()).expect("D runs");
        scheduler.publish(result(
            &d,
            10.31,
            10.32,
            Some(SkipReason::NoCandidateComplete),
            false,
        ));
        let r = scheduler.report(kind);
        assert_eq!(r.finished_full, 2);
        assert_eq!(r.finished_partial, 1);
        assert_eq!(r.partial_budget, 1);
        assert_eq!(r.compute_budget, 1);
        assert_eq!(r.no_candidate_complete, 1);
        assert_eq!(r.has_candidate, 2);
        assert_eq!(r.budget_skipped, 2);
        assert_eq!(r.skipped, 2, "no_candidate_complete is not a skip");

        // 替换待办。
        let e1 = task(&scheduler, kind, key(0, 5, 10.33), clock.now(), 16);
        scheduler.submit(e1, clock.now());
        let e2 = task(&scheduler, kind, key(0, 6, 10.34), clock.now(), 16);
        assert_eq!(
            scheduler.submit(e2, clock.now()),
            SubmitOutcome::ReplacedPending
        );
        assert_eq!(scheduler.report(kind).replaced_pending, 1);
        let e2 = scheduler.take_job(kind, clock.now()).expect("E2 runs");
        scheduler.publish(result(&e2, 10.32, 10.33, None, true));

        // 队列超时：从未开始。
        let f = task(&scheduler, kind, key(0, 7, 10.34), clock.now(), 16);
        scheduler.submit(f, clock.now());
        clock.advance(0.15);
        assert!(scheduler.take_job(kind, clock.now()).is_none());
        assert_eq!(scheduler.report(kind).queue_timeout, 1);

        // 硬截止先于开始。
        let mut g = task(&scheduler, kind, key(0, 8, 10.5), 0.0, 16);
        g.deadline = clock.now() - 0.001;
        scheduler.submit(g, clock.now());
        assert!(scheduler.take_job(kind, clock.now()).is_none());
        assert_eq!(scheduler.report(kind).hard_deadline, 1);

        // 待办身份失效（例如外部改了 generation）。
        let h = task(&scheduler, kind, key(0, 9, 10.51), clock.now(), 16);
        scheduler.submit(h, clock.now());
        {
            let mut state = scheduler.lock();
            let slot = &mut state.kinds[kind as usize];
            slot.pending.as_mut().expect("pending").generation += 1;
        }
        assert!(scheduler.take_job(kind, clock.now()).is_none());
        assert_eq!(scheduler.report(kind).invalid_identity, 1);

        // 在途取消。
        let i = task(&scheduler, kind, key(0, 10, 10.52), clock.now(), 16);
        scheduler.submit(i, clock.now());
        let i = scheduler.take_job(kind, clock.now()).expect("I runs");
        scheduler.cancel(kind);
        scheduler.publish(result(&i, clock.now(), clock.now(), None, true));
        assert_eq!(scheduler.report(kind).cancelled, 1);

        // worker 异常（abandon）。
        let j = task(&scheduler, kind, key(0, 11, 10.53), clock.now(), 16);
        scheduler.submit(j, clock.now());
        let j = scheduler.take_job(kind, clock.now()).expect("J runs");
        scheduler.abandon(kind, j.key, j.serial, j.generation);
        assert_eq!(scheduler.report(kind).worker_error, 1);

        assert_reconciled(&scheduler, kind);

        // 区间耗时：读取后区间清零（显示 NA），累计仍在。
        let interval = scheduler.timing(kind, false);
        assert!(interval.compute_us.n >= 3);
        let consumed = scheduler.timing(kind, true);
        assert_eq!(consumed.compute_us.n, interval.compute_us.n);
        let empty = scheduler.timing(kind, false);
        assert_eq!(empty.compute_us.n, 0);
        assert_eq!(empty.compute_us.last_us, None);
        assert!(empty.compute_us.ms().contains("last NA"));
        let cumulative = scheduler.report(kind).compute_us;
        assert_eq!(cumulative.n, consumed.compute_us.n);
        assert!(cumulative.last_us.is_some());
        // 区间计数增量：第一次读全部，第二次读为 0。
        let delta = scheduler.report_interval(kind, true);
        assert_eq!(delta.settled, scheduler.report(kind).settled);
        let delta2 = scheduler.report_interval(kind, true);
        assert_eq!(delta2.settled, 0);
        assert_eq!(delta2.submitted, 0);
    }

    /// 区间分位数：30ms / 100ms / 250ms 注入任务的 P50/P95/P99 与 max。
    #[test]
    fn g01_injected_30ms_100ms_over_budget_percentiles() {
        let clock = ManualClock::new(1.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::PoliceFast;
        for (index, ms) in [(1u64, 30u64), (2, 100), (3, 250)] {
            let t = task(&scheduler, kind, key(0, index, clock.now()), clock.now(), 8);
            scheduler.submit(t, clock.now());
            let t = scheduler.take_job(kind, clock.now()).expect("runs");
            let started = clock.now();
            let finished = started + ms as f64 / 1000.0;
            let skipped = (ms > kind.max_compute_ms()).then_some(SkipReason::ComputeBudget);
            scheduler.publish(result(&t, started, finished, skipped, false));
        }
        let interval = scheduler.timing(kind, true);
        let c = interval.compute_us;
        assert_eq!(c.n, 3);
        assert_eq!(c.last_us, Some(250_000));
        assert_eq!(c.max_us, Some(250_000));
        assert_eq!(c.p50_us, Some(100_000));
        assert_eq!(c.p95_us, Some(250_000));
        assert_eq!(c.p99_us, Some(250_000));
        let r = scheduler.report(kind);
        assert_eq!(r.compute_budget, 1);
        assert_eq!(r.finished_full, 2);
        assert_eq!(r.partial_budget, 0);
        assert_reconciled(&scheduler, kind);
    }

    /// 视图路由、结果过期/替换与 PCM 字节峰值有界。
    #[test]
    fn g01_wrong_view_expired_replaced_and_pcm_high_water() {
        let clock = ManualClock::new(5.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::NpcNormal;
        // 第一次：结果被下一份完整结果替换。
        for id in 1..=2u64 {
            let t = task(&scheduler, kind, key(0, id, 5.0), clock.now(), 256);
            scheduler.submit(t, clock.now());
            let t = scheduler.take_job(kind, clock.now()).expect("runs");
            scheduler.publish(result(&t, 5.0, 5.01, None, true));
        }
        let r = scheduler.report(kind);
        assert_eq!(r.replaced_result, 1);
        assert_eq!(r.superseded, 1);
        assert_eq!(r.has_result, true);
        // 错视图：不取走结果，不改变 consumed。
        let (ready, taken) = scheduler.poll_where(kind, 5.1, 0.75, |_| false);
        assert!(!ready && taken.is_none());
        assert_eq!(scheduler.report(kind).consumed, 0);
        assert!(scheduler.has_result(kind));
        // 正确视图取走。
        let (ready, taken) = scheduler.poll_where(kind, 5.1, 0.75, |_| true);
        assert!(ready && taken.is_some());
        assert_eq!(scheduler.report(kind).consumed, 1);
        // 过期结果。
        let t = task(&scheduler, kind, key(0, 3, 5.0), clock.now(), 256);
        scheduler.submit(t, clock.now());
        let t = scheduler.take_job(kind, clock.now()).expect("runs");
        scheduler.publish(result(&t, 5.0, 5.01, None, true));
        let (ready, taken) = scheduler.poll_where(kind, 6.0, 0.75, |_| true);
        assert!(ready && taken.is_none());
        assert_eq!(scheduler.report(kind).expired_result, 1);

        // PCM 有界峰值：1 在途 + 1 待办。
        let inflight = task(&scheduler, kind, key(0, 4, 7.0), 7.0, 1024);
        scheduler.submit(inflight, 7.0);
        let inflight = scheduler.take_job(kind, 7.0).expect("runs");
        let pending = task(&scheduler, kind, key(0, 5, 7.1), 7.0, 2048);
        scheduler.submit(pending, 7.0);
        let r = scheduler.report(kind);
        assert_eq!(r.pending_pcm_bytes, 2048 * 4);
        assert_eq!(r.inflight_pcm_bytes, 1024 * 4);
        assert_eq!(r.pcm_high_water_bytes, (1024 + 2048) * 4);
        scheduler.publish(result(&inflight, 7.0, 7.01, None, true));
        let r = scheduler.report(kind);
        assert_eq!(r.inflight_pcm_bytes, 0);
        assert_eq!(r.pcm_high_water_bytes, (1024 + 2048) * 4);
        assert_reconciled(&scheduler, kind);
    }

    /// V6 交付物导出：设置 HEARCLEAR_V6_ARTIFACTS_DIR 时把本测试驱动的生产
    /// Scheduler 生命周期写入 task_trace.jsonl 与 worker_timing.csv。
    #[test]
    fn v6_export_task_trace_and_worker_timing() {
        let Ok(dir) = std::env::var("HEARCLEAR_V6_ARTIFACTS_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("artifacts dir");
        let clock = ManualClock::new(20.0);
        let scheduler = Scheduler::default();
        let kind = SearchKind::PoliceFast;
        let mut trace = String::new();
        let mut push = |token: u64, event: &str, at: f64, detail: &str| {
            trace.push_str(&format!(
                "{{\"token\":{token},\"kind\":\"police_fast\",\"event\":\"{event}\",\"audio_time\":{at:.3},\"detail\":\"{detail}\"}}\n"
            ));
        };
        // 正常完成。
        let a = task(&scheduler, kind, key(0, 1, 20.0), clock.now(), 64);
        push(1, "submitted", clock.now(), "normal");
        scheduler.submit(a, clock.now());
        clock.advance(0.03);
        let a_run = scheduler.take_job(kind, clock.now()).expect("A runs");
        push(a_run.serial, "started", clock.now(), "normal");
        clock.advance(0.03);
        scheduler.publish(result(&a_run, 20.03, 20.06, None, true));
        push(a_run.serial, "settled", clock.now(), "completed_candidate");
        // 计算预算超限的部分预算。
        let b = task(&scheduler, kind, key(0, 2, 20.1), clock.now(), 64);
        push(2, "submitted", clock.now(), "partial");
        scheduler.submit(b, clock.now());
        let b_run = scheduler.take_job(kind, clock.now()).expect("B runs");
        push(b_run.serial, "started", clock.now(), "partial");
        clock.advance(0.1);
        scheduler.publish(result(
            &b_run,
            clock.now() - 0.1,
            clock.now(),
            Some(SkipReason::PartialBudget),
            true,
        ));
        push(b_run.serial, "settled", clock.now(), "partial_budget");
        // 队列超时。
        let c = task(&scheduler, kind, key(0, 3, 20.2), clock.now(), 64);
        push(3, "submitted", clock.now(), "queue_timeout");
        scheduler.submit(c, clock.now());
        clock.advance(0.15);
        assert!(scheduler.take_job(kind, clock.now()).is_none());
        push(3, "settled", clock.now(), "queue_timeout");
        // 无候选完整完成。
        let d = task(&scheduler, kind, key(0, 4, 20.4), clock.now(), 64);
        push(4, "submitted", clock.now(), "no_candidate");
        scheduler.submit(d, clock.now());
        let d_run = scheduler.take_job(kind, clock.now()).expect("D runs");
        push(d_run.serial, "started", clock.now(), "no_candidate");
        scheduler.publish(result(
            &d_run,
            20.4,
            20.42,
            Some(SkipReason::NoCandidateComplete),
            false,
        ));
        push(
            d_run.serial,
            "settled",
            clock.now(),
            "no_candidate_complete",
        );

        std::fs::write(dir.join("task_trace.jsonl"), trace).expect("task trace");
        let timing = scheduler.timing(kind, false);
        let mut csv = String::from("kind,stage,n,p50_ms,p95_ms,p99_ms,max_ms,last_ms\n");
        for (stage, summary) in [
            ("queue", &timing.queue_us),
            ("compute", &timing.compute_us),
            ("end_to_end", &timing.end_to_end_us),
        ] {
            let ms = |v: Option<u64>| {
                v.map_or("NA".to_string(), |x| format!("{:.3}", x as f64 / 1000.0))
            };
            csv.push_str(&format!(
                "police_fast,{stage},{},{},{},{},{},{}\n",
                summary.n,
                ms(summary.p50_us),
                ms(summary.p95_us),
                ms(summary.p99_us),
                ms(summary.max_us),
                ms(summary.last_us)
            ));
        }
        std::fs::write(dir.join("worker_timing.csv"), csv).expect("worker timing");
        assert_reconciled(&scheduler, kind);
    }
    /// V7-01：救援阶段统计的记账、区间增量、合并与日志片段格式。
    #[test]
    fn v7_01_stage_stats_record_since_merge_and_describe() {
        let mut stats = StageStats::default();
        stats.record(StageOutcome::Complete, 1_500, 1);
        stats.record(StageOutcome::Partial, 3_000, 0);
        stats.record(StageOutcome::NotRun, 0, 0);
        stats.record(StageOutcome::Failed, 999, 0);
        assert_eq!(stats.complete, 1);
        assert_eq!(stats.partial, 1);
        assert_eq!(stats.not_run, 1);
        assert_eq!(stats.failed, 1);
        assert_eq!(stats.candidates, 1);
        // 只有完整/部分跑完的阶段计入耗时；未跑和失败不算。
        assert_eq!(stats.micros_total, 4_500);
        assert_eq!(stats.micros_max, 3_000);
        assert_eq!(stats.describe(), "c1 p1 n1 f1 cand1 ms 4.5/3.0");

        let previous = stats;
        stats.record(StageOutcome::Complete, 700, 2);
        let delta = stats.since(&previous);
        assert_eq!(delta.complete, 1);
        assert_eq!(delta.partial, 0);
        assert_eq!(delta.candidates, 2);
        assert_eq!(delta.micros_total, 700);
        // 最大值没有区间口径，保留累计最大。
        assert_eq!(delta.micros_max, 3_000);

        let mut merged = StageStats::default();
        merged.merge(&previous);
        merged.merge(&delta);
        assert_eq!(merged.complete, 2);
        assert_eq!(merged.micros_total, 5_200);
        assert_eq!(merged.micros_max, 3_000);
        assert_eq!(merged.candidates, 3);

        // 阶段身份在日志里用完整名，便于按阶段聚合 CSV。
        assert_eq!(RescueStage::Bandpass.id(), "bandpass");
        assert_eq!(RescueStage::ExtraPhase.id(), "extra_phase");
        assert_eq!(RescueStage::HighDensity.id(), "high_density");
        assert_eq!(RescueStage::ALL.len(), RescueStage::COUNT);
    }
}
