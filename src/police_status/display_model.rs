#![allow(dead_code)]
//! 方案 V3 §07：显示模型契约。
//!
//! 这是卡面**唯一**的结构化描述：块（现场 / 人物 / 警方行动 …）、行、文字片段、
//! 时间列。渲染端只消费这里的结构，不再自己拼字，也不再从中文里反推语义。
//!
//! 三条硬约束：
//!
//! 1. 每个可着色、可动画的片段都必须能追溯到一条事实（`fact_refs`）；固定前缀
//!    （「未归属：」）可以没有引用。
//! 2. 行 ID 来自「角色 + 主体」，不用遍历下标，也不从文字哈希算——同一句话落在
//!    不同角色上不会共用动画身份。
//! 3. 显示模型**不是第二套事实真相**：它只携带事实的结构化投影（确定度、来源、
//!    时钟、修订号），真相仍在 `Status` 的事实表里。

use super::fact_view::{Certainty, FactView};
use super::lifecycle::Freshness;

/// 片段的语气。上游把颜色绑在语义上，这里保留同一套语义，渲染端再映射到色值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// 正文主色。
    Primary,
    /// 次要信息（辅助说明）。
    Secondary,
    /// 历史事实。
    Historical,
    /// 未确认（可能）。
    Uncertain,
    /// 时间列。
    Time,
    /// 目视。
    Visual,
    /// 已转述。
    Reported,
    /// 正在响应。
    Responding,
    /// 搜寻状态。
    Search,
    /// 已结束。
    Ended,
    /// 确认的威胁。
    ThreatConfirmed,
    /// 可能的威胁。
    ThreatPossible,
    /// 历史的威胁。
    ThreatHistorical,
    /// 警方行动。
    PoliceAction,
    /// 追踪信号。
    Tracker,
}

/// 块的类别与卡面顺序一致：重大事件 → 现场 → 威胁 → 人物 → 警方行动 → 追踪。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Event,
    Scene,
    Threat,
    People,
    Unassigned,
    Support,
    Tracker,
}

impl BlockKind {
    /// 块的名字，只用于调试与快照。
    pub fn label(&self) -> &'static str {
        match self {
            BlockKind::Event => "事件",
            BlockKind::Scene => "现场",
            BlockKind::Threat => "威胁",
            BlockKind::People => "人物",
            BlockKind::Unassigned => "未归属",
            BlockKind::Support => "警方行动",
            BlockKind::Tracker => "追踪",
        }
    }

    /// 卡面上的先后顺序（数字小的在前）。
    pub fn order(self) -> u8 {
        match self {
            BlockKind::Event => 0,
            BlockKind::Scene => 1,
            BlockKind::Threat => 2,
            BlockKind::People => 3,
            BlockKind::Unassigned => 4,
            BlockKind::Support => 5,
            BlockKind::Tracker => 6,
        }
    }
}

/// 块的排版方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 普通单列。
    Rows,
    /// 双人网格（恰好两个明确主体且宽度足够时）。
    PeopleGrid,
}

/// 时间列的语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeKind {
    /// 最后一次被接受的有效通报。
    LastReport,
    /// 最后一次观察（目视）时间。
    LastObservation,
    /// 最后一次确认。
    Confirmation,
}

/// 右对齐的时间列。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTime {
    /// 这个时间指向哪一刻。
    pub reference_at: f64,
    /// 时间的语义。
    pub kind: TimeKind,
    /// 桶好的显示文字（「刚刚」「20 秒前」「1 分钟前」）。
    pub bucket_text: String,
}

/// 一个可单独上色的文字片段。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplaySpan {
    /// 稳定身份：块 + 行 + 片段序号。
    pub id: String,
    /// 追溯到哪条事实（可空：固定前缀）。
    pub fact_refs: Vec<String>,
    /// 文字。
    pub text: String,
    /// 语气。
    pub tone: Tone,
    /// 生命周期状态。
    pub freshness: Freshness,
    /// 确定度。
    pub certainty: Certainty,
    /// 语义修订号：同一句话重新确认不会涨。
    pub semantic_revision: u32,
    /// 最近一次语义变化时间。
    pub last_changed_at: f64,
}

/// 一行显示内容。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayLine {
    /// 稳定身份：角色 + 主体。
    pub id: String,
    /// 文字片段。
    pub spans: Vec<DisplaySpan>,
    /// 时间列（只有位置 / 警力 / 追踪有）。
    pub time: Option<DisplayTime>,
    /// 同一块内的显示优先级（数字小的在前）。
    pub priority: u8,
}

/// 人物网格里的一个人。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayPerson {
    /// 主体 ID。
    pub subject_id: String,
    /// 显示名。
    pub label: String,
    /// 这个人的情报行。
    pub lines: Vec<DisplayLine>,
}

/// 一个显示块。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayBlock {
    /// 稳定身份。
    pub id: String,
    /// 块的类别。
    pub kind: BlockKind,
    /// 块标题（人物块用主体名，未归属块用「未归属」）。
    pub label: String,
    /// 块的优先级（数字小的在前）。
    pub priority: u8,
    /// 排版方式。
    pub layout: Layout,
    /// 单列内容。
    pub lines: Vec<DisplayLine>,
    /// 人物网格内容。
    pub people: Vec<DisplayPerson>,
}

/// 卡头。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayHeading {
    /// 标题片段。
    pub spans: Vec<DisplaySpan>,
    /// 标题语气。
    pub tone: Tone,
    /// 标题右侧时间：整卡最后一次有效通报。
    pub time: Option<DisplayTime>,
}

/// 整张卡的显示模型。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayCard {
    /// 本轮警情的标识（同一轮里不变，跨轮会变）。
    pub incident_epoch: String,
    /// 卡头。
    pub heading: DisplayHeading,
    /// 内容块。
    pub blocks: Vec<DisplayBlock>,
    /// 最后一次被接受的有效通报时间。
    pub last_effective_report_at: Option<f64>,
    /// 下一个会因为时间推移而变化的时间点。
    pub next_temporal_change_at: Option<f64>,
}

impl DisplayCard {
    /// 卡上所有行的文字（按顺序），用于快照测试。
    pub fn line_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        for block in &self.blocks {
            for line in &block.lines {
                texts.push(line.spans.iter().map(|span| span.text.as_str()).collect());
            }
            for person in &block.people {
                for line in &person.lines {
                    texts.push(line.spans.iter().map(|span| span.text.as_str()).collect());
                }
            }
        }
        texts
    }
}

/// 事实视图 → 显示片段：语气由确定度与生命周期决定。
pub(crate) fn tone_of(view: &FactView) -> Tone {
    if view.is_historical() {
        return Tone::Historical;
    }
    if view.is_possible() {
        return Tone::Uncertain;
    }
    match view.kind {
        super::CardFieldKind::Threat => Tone::ThreatConfirmed,
        super::CardFieldKind::Support | super::CardFieldKind::PoliceLocation => Tone::PoliceAction,
        super::CardFieldKind::Tracker => Tone::Tracker,
        _ => Tone::Primary,
    }
}
