#![allow(dead_code)]
//! 方案 V3 §04 / §07：结构化事实视图（FactView）。
//!
//! `Status` 里存的是「事实」（`FieldKey` + `KnownField`），卡面需要的是「这一条
//! 事实现在该怎么说」。中间这一步以前是在 `Card::fields` 里用一串中文扛过去的，
//! 于是组合器只能从中文里反解语义（「这是不是驾驶关系」「这个地点属于谁」）。
//!
//! `FactView` 把中间这一步显式化：它带的是结构化字段（目标、细节、主体、槽位、
//! 组件、确定度、证据来源、时间范围、三个时钟、生命周期状态），文本只是这些
//! 结构化字段的一个**投影**，不是反过来。组合器只读结构化字段决定语气、归属和
//! 时间槽，文字本身由 `field_text` 从同一份结构化字段生成——所以「组合器从中文
//! 反解语义」这件事从此不存在。

use std::collections::BTreeMap;

use super::lifecycle::Freshness;
use super::{CardFieldKind, CardSubject};

/// 一条事实的确定度。三个维度（确定度 / 时间范围 / 生命周期）互相独立。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Certainty {
    /// 已确认。
    Confirmed,
    /// 「可能」——转述或未确认。
    Possible,
    /// 历史叙述：说过，但不代表现在。
    Historical,
    /// 未知（上游没给确定度）。
    Unknown,
}

impl Certainty {
    /// 已经不再是「现在」的事实。
    pub(crate) fn is_stale_kind(self) -> bool {
        matches!(self, Certainty::Historical)
    }
}

/// 一条事实的结构化视图。
#[derive(Clone, Debug)]
pub(crate) struct FactView {
    /// 事实目标（如 `mobility` / `location` / `threat`）。
    pub target: String,
    /// 事实细节（位置槽位、衣着部位等）。
    pub detail: String,
    /// 主体 ID（`suspect_a` / `suspect_b` / 空）。
    pub subject_id: String,
    /// 主体显示名。
    pub subject: Option<CardSubject>,
    /// 位置槽位（`known` / `historical` / `travel_direction` …）；其它目标为空。
    pub slot: String,
    /// 显示类别。
    pub kind: CardFieldKind,
    /// 生效的值（已经按组件时钟裁剪过：过期组件不在里面）。
    pub values: BTreeMap<String, String>,
    /// 由结构化字段生成的中文投影。
    pub text: String,
    /// 观察时间（播报推定时间）。
    pub observed_at: f64,
    /// 最近一次有效通报时间。
    pub last_reported_at: f64,
    /// 最近一次语义变化时间。
    pub last_changed_at: f64,
    /// 语义修订号。
    pub revision: u32,
    /// 生命周期状态。
    pub freshness: Freshness,
    /// 确定度。
    pub certainty: Certainty,
    /// 证据来源（警员 / 目击者 / 监控 / 追踪器 / 调度中心）。
    pub evidence_source: String,
    /// 时间范围（`historical` / `future` / 未指定）。
    pub time_scope: String,
    /// 动作阶段（`reported` 表示只是转述）。
    pub action_phase: String,
    /// 这一条只是「转述」而非执行。
    pub reported: bool,
    /// 距离现在多少秒（渲染端的时间桶）。
    pub age_seconds: Option<u32>,
}

impl FactView {
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// 是否只是「可能」。
    pub(crate) fn is_possible(&self) -> bool {
        self.certainty == Certainty::Possible
    }

    /// 是否是历史叙述。
    pub(crate) fn is_historical(&self) -> bool {
        self.certainty == Certainty::Historical
    }

    /// 是否已经过了新鲜窗口（文字要变淡，但内容还在）。
    pub(crate) fn is_dimmed(&self) -> bool {
        self.freshness.dimmed()
    }

    /// 事实的稳定标识：目标 + 细节 + 主体。显示片段用它回溯事实。
    pub(crate) fn fact_id(&self) -> String {
        if self.subject_id.is_empty() {
            format!("{}/{}", self.target, self.detail)
        } else {
            format!("{}/{}/{}", self.target, self.detail, self.subject_id)
        }
    }

    /// 这一条事实是不是「整体过期到该收起来」。
    pub(crate) fn is_expired(&self) -> bool {
        !self.freshness.visible()
    }
}

/// 从事实的原始值推出确定度。
pub(crate) fn certainty_of(values: &BTreeMap<String, String>) -> Certainty {
    let evidence = values.get("evidenceCertainty").map(String::as_str);
    let scope = values.get("timeScope").map(String::as_str);
    if scope == Some("historical") {
        return Certainty::Historical;
    }
    match evidence {
        Some("possible") => Certainty::Possible,
        Some("confirmed") => Certainty::Confirmed,
        _ => Certainty::Unknown,
    }
}
