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
pub enum Certainty {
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

/// 一条事实的确定程度与时态。四个维度各自独立，谁也不覆盖谁
/// （方案 V4 §5.1 / E18）。
///
/// 旧实现把「时态是历史」直接折进 `Certainty::Historical` 就返回，于是
/// 「历史上的一次疑似目击」既不是疑似也不是历史，两种说法都没了。现在
/// 证据确定程度、领域确定程度、原始时态、证据来源分开存，组合出来的
/// 显示文案再由组合器决定。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CertaintyProfile {
    /// 证据确定程度：警方确认 / 疑似 / 未知。
    pub evidence: Certainty,
    /// 证据确定程度的原始取值（`asserted` / `confirmed` / `possible` …）。
    pub evidence_raw: String,
    /// 领域内确定程度（威胁等自带 `certainty` 的事实）。
    pub domain: Certainty,
    /// 领域内确定程度的原始取值。
    pub domain_raw: String,
    /// 原始时态（`current` / `historical` / `future` / `event_time`）。
    pub time_scope: String,
    /// 证据来源（警员 / 目击者 / 监控 / 追踪器 / 调度中心）。
    pub source: String,
}

impl CertaintyProfile {
    /// 是不是「疑似」：证据或领域任一为疑似就是疑似。
    pub(crate) fn is_possible(&self) -> bool {
        matches!(self.evidence, Certainty::Possible) || matches!(self.domain, Certainty::Possible)
    }

    /// 是不是「历史上说的」。
    pub(crate) fn is_historical_scope(&self) -> bool {
        self.time_scope == "historical"
    }

    /// 是不是「还没发生」（命令、计划）。
    pub(crate) fn is_future(&self) -> bool {
        self.time_scope == "future"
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
    /// 本条事实出自哪一次播报（音频实例 ID）。
    ///
    /// 只有同一次播报里的两条事实才可能互为同一份报告的组成部分；
    /// 同一个音频实例被重新应用时也保持相同，用于把同报告关系与
    /// 「碰巧在同一秒被观察到」区分开（U03）。
    pub report_source: String,
    /// 生命周期状态。
    pub freshness: Freshness,
    /// 确定程度与时态（四个维度独立）。
    pub certainty_profile: CertaintyProfile,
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
    /// 每个组件各自的生命周期状态（组件名 → Freshness）。
    ///
    /// 一条事实由若干部件组成：一辆车的型号和「正在行驶」不是一回事，
    /// 衣着的一个部位也不该跟着另一个部位一起变旧（§04.2 / E12）。组合器
    /// 用这张表决定某个部件还能不能写、要不要改写成「最后通报…」。
    pub components: Vec<(String, Freshness)>,
    /// 每个组件的内容修订号：组件语义值变了才变，时钟刷新、重新通报同样
    /// 内容和老化都不变（U04）。没有组件的目标为空。
    pub component_revisions: Vec<(String, u32)>,
    /// 每个组件各自的时钟（组件名 → 该组件最后一次更新的音频时刻）。
    ///
    /// 与 `component_slice` / `component_states` 使用同一个 `keys::component_clock`
    /// 口径：只更新了颜色的载具，车型仍按自己的旧时钟老化。组合器据此预约
    /// 下一次生命周期变化，而不是拿整条事实的 `observed_at` 顶替。
    pub component_clocks: Vec<(String, f64)>,
}

impl FactView {
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// 某个组件现在的生命周期状态；没登记组件的事实返回 `None`。
    pub(crate) fn component_state(&self, name: &str) -> Option<Freshness> {
        self.components
            .iter()
            .find(|(component, _)| component == name)
            .map(|(_, state)| *state)
    }

    /// 这个组件还该不该出现在卡面上（没登记就按整条事实现状判断）。
    pub(crate) fn component_visible(&self, name: &str) -> bool {
        self.component_state(name)
            .map(Freshness::visible)
            .unwrap_or_else(|| self.freshness.visible())
    }

    /// 这个组件是否已经旧到只能写「最后通报…」。
    pub(crate) fn component_dimmed(&self, name: &str) -> bool {
        self.component_state(name)
            .map(Freshness::dimmed)
            .unwrap_or_else(|| self.freshness.dimmed())
    }

    /// 某个组件的内容修订号；没有登记组件的事实返回 `None`。
    pub(crate) fn component_revision(&self, name: &str) -> Option<u32> {
        self.component_revisions
            .iter()
            .find(|(component, _)| component == name)
            .map(|(_, revision)| *revision)
    }

    /// 某个组件的更新时钟；没有登记组件的事实返回 `None`。
    pub(crate) fn component_clock(&self, name: &str) -> Option<f64> {
        self.component_clocks
            .iter()
            .find(|(component, _)| component == name)
            .map(|(_, clock)| *clock)
    }

    /// 覆盖若干组件的合成身份与修订号（显示片段合并多个组件时使用）。
    ///
    /// 身份取实际存在的组件名排序后以 `+` 连接；只有其中任一组件的语义
    /// 内容变化，修订号才变化。
    pub(crate) fn component_scope(&self, names: &[&str]) -> Option<(String, u32)> {
        let mut present: Vec<&str> = names
            .iter()
            .copied()
            .filter(|name| self.component_revision(name).is_some())
            .collect();
        present.sort_unstable();
        present.dedup();
        if present.is_empty() {
            return None;
        }
        let mut hash: u32 = 0x811c_9dc5;
        for name in &present {
            let revision = self.component_revision(name).unwrap_or(0);
            for byte in name.as_bytes().iter().chain(revision.to_le_bytes().iter()) {
                hash ^= u32::from(*byte);
                hash = hash.wrapping_mul(0x0100_0193);
            }
        }
        Some((present.join("+"), hash.max(1)))
    }

    /// 所有已登记组件的合成身份与修订号（整条事实文本片段使用）。
    pub(crate) fn whole_component_scope(&self) -> Option<(String, u32)> {
        let names: Vec<&str> = self
            .component_revisions
            .iter()
            .map(|(component, _)| component.as_str())
            .collect();
        self.component_scope(&names)
    }

    /// 是否只是「可能」。
    pub(crate) fn is_possible(&self) -> bool {
        self.certainty_profile.is_possible()
    }

    /// 是否是历史叙述（报告本身就是讲过去的事）。
    pub(crate) fn is_historical(&self) -> bool {
        self.certainty_profile.is_historical_scope()
    }

    /// 显示层要不要历史化（过期到「最后已知 / 上次通报」那一档）。
    pub(crate) fn is_stale_view(&self) -> bool {
        self.freshness.dimmed()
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

/// 从事实的原始值推出确定程度与时态（方案 V4 §5.1 / E18）。
///
/// 注意：这里**不**再让「时态是历史」盖掉「疑似」。历史上的一次疑似目击
/// 同时是历史叙述和疑似，两件事都要能查得到。
pub(crate) fn certainty_profile(values: &BTreeMap<String, String>) -> CertaintyProfile {
    let evidence_raw = values.get("evidenceCertainty").cloned().unwrap_or_default();
    let domain_raw = values.get("certainty").cloned().unwrap_or_default();
    let evidence = match evidence_raw.as_str() {
        "possible" | "suspected" => Certainty::Possible,
        "confirmed" => Certainty::Confirmed,
        _ => Certainty::Unknown,
    };
    let domain = match domain_raw.as_str() {
        "possible" | "suspected" => Certainty::Possible,
        "confirmed" => Certainty::Confirmed,
        _ => Certainty::Unknown,
    };
    CertaintyProfile {
        evidence,
        evidence_raw,
        domain,
        domain_raw,
        time_scope: values.get("timeScope").cloned().unwrap_or_default(),
        source: values
            .get("evidenceSource")
            .or_else(|| values.get("source"))
            .cloned()
            .unwrap_or_default(),
    }
}
