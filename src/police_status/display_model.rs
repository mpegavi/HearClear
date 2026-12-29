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
use super::render_policy::RedrawReasons;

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

/// 一条事实在卡面上的投影结论（追踪用，L17 `card.projection`）。
///
/// 卡上现在有哪些行由 `card.model`（L16）给出；但「某条事实为什么没上卡」
/// 只能逐条回答：每条事实要么进了标题、要么上了卡、要么被某一条规则挡掉
/// （生命周期到期、没有可显示类别、没有可渲染内容、文字为空）。
#[derive(Clone, Debug, PartialEq)]
pub struct Projection {
    /// 事实身份（`target/detail/subject`）。
    pub fact_id: String,
    /// 显示类别。
    pub kind: &'static str,
    /// `projected`（上了卡）/ `heading`（只进了标题）/ `filtered`（被挡掉）。
    pub decision: &'static str,
    /// `filtered` 时的原因。
    pub reason: &'static str,
    /// 生命周期档位。
    pub freshness: &'static str,
    /// 事实的观察时刻（音频时钟）。
    pub observed_at: f64,
    /// 上卡时的文字（被挡掉时为空）。
    pub text: String,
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
    /// 片段对应的语义组件身份（如 `mode` / `model` / `direction`；整条事实级片段为空）。
    pub component: String,
    /// 组件内的内容修订号：组件值变了才涨，时钟刷新与老化不变（U04）。
    pub component_revision: u32,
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
    /// 这一行事实的年龄（秒）。只用于「刚出现 6 秒内弹一次提示」，不参与配色。
    pub age: Option<u32>,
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
    /// 这张卡是在哪个音频时刻组装的。
    ///
    /// 渲染端用它把"下一次变化"换算成时长：两个时钟不直接相减，只比时长
    /// （方案 V4 §04.4）。
    pub built_at: f64,
    /// 这张卡会在哪个音频时刻自动收起（「已归档」/结束摘要的收尾）；`None` 表示不自动收起。
    pub collapse_at: Option<f64>,
    /// 输入事实的真实语义修订指纹（由 `Intelligence` 计算，覆盖尚未删除但
    /// 因自然老化/组件过期而暂时不显示的事实）。0 表示未提供，退回按可见
    /// 片段计算（仅测试手工构造的卡使用）。
    pub fact_revision: u64,
}

impl DisplayCard {
    /// 距离下一次时间显示变化还有多久（音频秒）。
    ///
    /// `None` 表示这张卡没有会随时间推移而变的显示内容。
    pub fn seconds_until_temporal_change(&self) -> Option<f64> {
        self.next_temporal_change_at
            .map(|at| (at - self.built_at).max(0.0))
    }

    /// 这张卡是不是「只剩事件、事件已过期」的已归档卡：停几秒后自动收起。
    pub fn is_archive_only(&self) -> bool {
        self.heading
            .spans
            .iter()
            .any(|span| span.id == HEADING_ARCHIVE_ONLY_ID)
    }

    /// 这张卡会不会自动收起（已归档事件 / 结束摘要）：底部显示收起倒计时。
    pub fn is_collapsing(&self) -> bool {
        self.collapse_at.is_some()
    }
}

impl DisplayCard {
    /// 卡面有没有正文（事实行 / 人物）。
    ///
    /// 刚开一轮时只有「区域警戒 / 失去目视」这类阶段事实（它们只进标题），
    /// 正文是空的：这种只有标题的卡不单独上屏，等第一条有内容的播报再出现，
    /// 免得看起来像「第一句没收到」。
    pub fn has_body(&self) -> bool {
        self.blocks.iter().any(|block| {
            !block.lines.is_empty()
                || block
                    .people
                    .iter()
                    .any(|person| !person.lines.is_empty() || !person.label.trim().is_empty())
        })
    }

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

/// 事件过期后，标题下「此前 · …」那行小字在标题片段里的身份。
pub const HEADING_ARCHIVED_EVENT_ID: &str = "heading/archived";
/// 只剩事件、事件也已过期时，整张卡进入「已归档」态的标题片段身份。
pub const HEADING_ARCHIVE_ONLY_ID: &str = "heading/archive-only";

/// 背景色（方案 §08.2）：`#121214`，62% 不透明（158/255）。
pub const BACKGROUND_RGB: [u8; 3] = [0x12, 0x12, 0x14];
/// 分隔线（普通 / 搜寻）。
pub const SEPARATOR_RGB: [u8; 3] = [0xFF, 0xFF, 0xFF];
pub const SEPARATOR_SEARCH_RGB: [u8; 3] = [0xE8, 0xB6, 0x6A];

/// 语气 → sRGB。渲染端只做一次 `police_ink`（RGB→BGRA）转换，见方案 §08.3。
pub fn tone_rgb(tone: Tone) -> [u8; 3] {
    match tone {
        Tone::Primary => [0xF1, 0xF2, 0xF4],
        Tone::Secondary => [0xB0, 0xB4, 0xBB],
        Tone::Historical => [0xC0, 0xC5, 0xCC],
        Tone::Uncertain => [0xBF, 0xC4, 0xCC],
        Tone::Time => [0xAD, 0xB4, 0xBE],
        Tone::Visual => [0xFF, 0xFF, 0xFF],
        Tone::Reported => [0xD1, 0xD6, 0xDE],
        Tone::Responding => [0xA9, 0xC8, 0xDC],
        Tone::Search => [0xE8, 0xB6, 0x6A],
        Tone::Ended => [0xB0, 0xB4, 0xBB],
        Tone::ThreatConfirmed => [0xFF, 0x8B, 0x85],
        Tone::ThreatPossible => [0xE7, 0xC4, 0x8B],
        Tone::ThreatHistorical => [0xE0, 0xA0, 0x9C],
        Tone::PoliceAction => [0xA9, 0xC8, 0xDC],
        Tone::Tracker => [0xA5, 0xD0, 0xCC],
    }
}

fn feed(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x100_0000_01b3);
    }
}

impl DisplayCard {
    /// 语义指纹：事实身份 + 语义修订号。
    ///
    /// 只回答"是不是同一批事实、有没有改动"，不问文字长什么样、也不问时间走到
    /// 哪一步。事实自然老化、重新确认、时间桶变化都不会改这个指纹
    /// （方案 V4 §04.2 / E17）。
    ///
    /// 指纹按「事实 → 修订号」排序去重，所以组件到期、文字改写不会误报成
    /// 新情报；事实增删改才会变。
    pub fn semantic_signature(&self) -> u64 {
        // 生产卡带输入事实修订指纹：组件自然过期隐藏、时间桶变化不会改变
        // 它，只有事实真实增删改才会变（C07/T20）。
        if self.fact_revision != 0 {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            feed(&mut hash, self.incident_epoch.as_bytes());
            feed(&mut hash, &self.fact_revision.to_le_bytes());
            return hash;
        }
        let mut facts: Vec<(String, u32)> = Vec::new();
        for span in &self.heading.spans {
            for fact in &span.fact_refs {
                facts.push((fact.clone(), span.semantic_revision));
            }
        }
        for block in &self.blocks {
            for line in &block.lines {
                for span in &line.spans {
                    for fact in &span.fact_refs {
                        facts.push((fact.clone(), span.semantic_revision));
                    }
                }
            }
            for person in &block.people {
                for line in &person.lines {
                    for span in &line.spans {
                        for fact in &span.fact_refs {
                            facts.push((fact.clone(), span.semantic_revision));
                        }
                    }
                }
            }
        }
        facts.sort();
        facts.dedup();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        feed(&mut hash, self.incident_epoch.as_bytes());
        for (fact, revision) in facts {
            feed(&mut hash, fact.as_bytes());
            feed(&mut hash, &revision.to_le_bytes());
        }
        hash
    }

    /// 可见输出指纹：最终画出来的文字与语气。
    ///
    /// 不含生命周期（`freshness`）与时间桶：事实从 Fresh 走到 Known、但文字与
    /// 颜色都没变时，不该做一次无意义重绘（方案 V4 §04.3 / E17）。
    pub fn visible_signature(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        feed(&mut hash, self.incident_epoch.as_bytes());
        for span in &self.heading.spans {
            feed(&mut hash, span.text.as_bytes());
            feed(&mut hash, &[span.tone as u8]);
        }
        feed(&mut hash, &[self.heading.tone as u8]);
        for block in &self.blocks {
            feed(&mut hash, block.label.as_bytes());
            for line in &block.lines {
                for span in &line.spans {
                    feed(&mut hash, span.text.as_bytes());
                    feed(&mut hash, &[span.tone as u8]);
                }
            }
            for person in &block.people {
                feed(&mut hash, person.label.as_bytes());
                for line in &person.lines {
                    for span in &line.spans {
                        feed(&mut hash, span.text.as_bytes());
                        feed(&mut hash, &[span.tone as u8]);
                    }
                }
            }
        }
        hash
    }

    /// 时间显示指纹：时间列实际显示出来的桶文字。
    ///
    /// 时间往前走只改这里：要让时间列刷新，但不该重放"新情报"高亮。
    pub fn temporal_signature(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        if let Some(time) = &self.heading.time {
            feed(&mut hash, time.bucket_text.as_bytes());
            feed(&mut hash, &[time.kind as u8]);
        }
        for block in &self.blocks {
            for line in &block.lines {
                if let Some(time) = &line.time {
                    feed(&mut hash, line.id.as_bytes());
                    feed(&mut hash, time.bucket_text.as_bytes());
                    feed(&mut hash, &[time.kind as u8]);
                }
            }
            for person in &block.people {
                for line in &person.lines {
                    if let Some(time) = &line.time {
                        feed(&mut hash, line.id.as_bytes());
                        feed(&mut hash, time.bucket_text.as_bytes());
                        feed(&mut hash, &[time.kind as u8]);
                    }
                }
            }
        }
        hash
    }

    /// 布局指纹：块种类、块标签、排版方式、行数与优先级。
    pub fn layout_signature(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for block in &self.blocks {
            feed(&mut hash, &[block.kind as u8]);
            feed(&mut hash, block.label.as_bytes());
            feed(&mut hash, &[block.layout as u8]);
            feed(&mut hash, &[block.priority]);
            feed(&mut hash, &(block.lines.len() as u16).to_le_bytes());
            for line in &block.lines {
                feed(&mut hash, &[line.priority]);
            }
            feed(&mut hash, &(block.people.len() as u16).to_le_bytes());
            for person in &block.people {
                feed(&mut hash, person.subject_id.as_bytes());
                feed(&mut hash, &(person.lines.len() as u16).to_le_bytes());
            }
        }
        hash
    }

    /// 两张卡的差异：把"事实内容 / 可见输出 / 时间显示 / 布局"分开。
    ///
    /// 动画状态由渲染端自己判断（淡入、淡出、高亮、高度过渡还没结束），
    /// 所以这里不填 `animation_active`。
    pub fn diff(&self, other: &Self) -> RedrawReasons {
        RedrawReasons {
            content_changed: self.semantic_signature() != other.semantic_signature(),
            visible_changed: self.visible_signature() != other.visible_signature(),
            temporal_changed: self.temporal_signature() != other.temporal_signature(),
            layout_changed: self.layout_signature() != other.layout_signature(),
            animation_active: false,
        }
    }

    /// 两张卡说的是不是同一件事（语义一致）。
    ///
    /// 文字变化（例如事实老化成"最后已知…"）不算换了事实；事实增删改才算。
    pub fn same_facts(&self, other: &Self) -> bool {
        self.semantic_signature() == other.semantic_signature()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn span(id: &str, fact: &str, text: &str, revision: u32) -> DisplaySpan {
        DisplaySpan {
            id: id.to_owned(),
            fact_refs: vec![fact.to_owned()],
            text: text.to_owned(),
            tone: Tone::Primary,
            freshness: Freshness::Fresh,
            certainty: Certainty::Confirmed,
            semantic_revision: revision,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        }
    }

    fn heading(bucket: &str) -> DisplayHeading {
        DisplayHeading {
            spans: vec![DisplaySpan {
                id: "heading/s0".to_owned(),
                fact_refs: Vec::new(),
                text: "目视追捕".to_owned(),
                tone: Tone::Visual,
                freshness: Freshness::Fresh,
                certainty: Certainty::Unknown,
                semantic_revision: 0,
                component: String::new(),
                component_revision: 0,
                last_changed_at: 0.0,
            }],
            tone: Tone::Visual,
            time: Some(DisplayTime {
                reference_at: 10.0,
                kind: TimeKind::LastReport,
                bucket_text: bucket.to_owned(),
            }),
        }
    }

    fn card(spans: Vec<DisplaySpan>, bucket: &str) -> DisplayCard {
        DisplayCard {
            incident_epoch: "incident-0.000".to_owned(),
            heading: heading(bucket),
            blocks: vec![DisplayBlock {
                id: "b0".to_owned(),
                kind: BlockKind::Scene,
                label: String::new(),
                priority: 0,
                layout: Layout::Rows,
                lines: vec![DisplayLine {
                    id: "b0/l0".to_owned(),
                    spans,
                    time: None,
                    age: Some(5),
                    priority: 0,
                }],
                people: Vec::new(),
            }],
            last_effective_report_at: Some(10.0),
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        }
    }

    #[test]
    fn heading_only_cards_have_no_body() {
        // 只有标题（刚开一轮的纯阶段事实）的卡没有正文：插件据此不让这种
        // 「空卡」单独上屏；有事实行或人物行的卡才算有正文。
        let empty = DisplayCard {
            incident_epoch: "incident-0.000".to_owned(),
            heading: heading("刚刚"),
            blocks: Vec::new(),
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 1,
        };
        assert!(!empty.has_body());
        let filled = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "刚刚");
        assert!(filled.has_body());
    }

    #[test]
    fn a_time_bucket_change_redraws_without_replaying_the_highlight() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let after = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "10秒前");
        let diff = after.diff(&before);
        assert!(diff.temporal_changed);
        assert!(!diff.content_changed);
        assert!(!diff.visible_changed);
        assert!(diff.needs_redraw());
        assert!(!diff.replays_highlight());
    }

    #[test]
    fn an_aging_fact_without_a_text_change_needs_no_redraw() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let mut aged = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        aged.blocks[0].lines[0].spans[0].freshness = Freshness::Known;
        let diff = aged.diff(&before);
        assert!(!diff.content_changed);
        assert!(!diff.visible_changed);
        assert!(!diff.temporal_changed);
        assert!(!diff.layout_changed);
        assert!(!diff.needs_redraw());
    }

    #[test]
    fn an_aging_fact_that_changes_its_wording_redraws_but_does_not_highlight() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let after = card(
            vec![span("s0", "mobility/a", "最后已知载具：红色跑车", 1)],
            "5秒前",
        );
        let diff = after.diff(&before);
        assert!(diff.visible_changed);
        assert!(!diff.content_changed);
        assert!(diff.needs_redraw());
        assert!(!diff.replays_highlight());
    }

    #[test]
    fn a_new_fact_replays_the_highlight() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let after = card(
            vec![
                span("s0", "mobility/a", "驾驶红色跑车", 1),
                span("s1", "location/b", "最后已知位置：旧码头", 1),
            ],
            "5秒前",
        );
        let diff = after.diff(&before);
        assert!(diff.content_changed);
        assert!(diff.needs_redraw());
        assert!(diff.replays_highlight());
    }

    #[test]
    fn a_reconfirmed_fact_does_not_replay_the_highlight() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let after = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let diff = after.diff(&before);
        assert!(!diff.content_changed);
        assert!(!diff.needs_redraw());
        assert!(after.same_facts(&before));
    }

    #[test]
    fn a_changed_revision_counts_as_new_content() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let after = card(vec![span("s0", "mobility/a", "驾驶蓝色跑车", 2)], "5秒前");
        let diff = after.diff(&before);
        assert!(diff.content_changed);
        assert!(diff.visible_changed);
        assert!(diff.replays_highlight());
        assert!(!after.same_facts(&before));
    }

    #[test]
    fn a_layout_change_is_reported_on_its_own() {
        let before = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        let mut after = card(vec![span("s0", "mobility/a", "驾驶红色跑车", 1)], "5秒前");
        after.blocks[0].layout = Layout::PeopleGrid;
        let diff = after.diff(&before);
        assert!(diff.layout_changed);
        assert!(!diff.content_changed);
        assert!(!diff.visible_changed);
        assert!(diff.needs_redraw());
        assert!(!diff.replays_highlight());
    }
}
