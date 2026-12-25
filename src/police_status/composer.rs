//! 结构化情报组合层。
//!
//! `Card::fields` 是「一条事实一行」的扁平列表（文本来自 `field_text()`）。这一层
//! 只负责把扁平事实重新组织成卡片上的五个区域，并把同一区域的碎片合成自然中文
//! 短句：
//!
//! * 衣着「上装 · 黑色 · 夹克」写成「黑色夹克」，多件并成「黑色夹克、蓝色牛仔裤」；
//! * 外貌「男性 · 高个子 · 短发」按逗号串成「男性，高个子，短发」；
//! * 支援单位从 chip 改成一句话「空中一号在途、特警已到场」；
//! * 同一时刻的位置与载具合成「在市中心驾驶黑色轿车」。
//!
//! 组合只改**显示文字**，不回写 `Card::fields`，也不参与任何事实判断。事实的
//! 准确性、归属和生命周期完全由 `police_status` 主体决定，这一层拿到的已经是
//! 过滤干净的最后一版情报。

use std::collections::BTreeMap;

use super::CardFieldKind;
use super::{keys, lifecycle};
#[cfg(test)]
use super::{Card, CardField, CardLine, CardSection, CardSectionKind, CardSpan};

/// 不同阶段词说明这是「移动方式」而不是「车辆名词」，遇到就不要和颜色直接粘。
#[cfg(test)]
const MODE_WORDS: [&str; 8] = [
    "乘车",
    "徒步",
    "空中",
    "游泳",
    "跳伞",
    "列车",
    "自行车",
    "摩托车",
];

/// 衣着类事实的前缀段名，属于需求里要取消的「冗余字段名称」。
#[cfg(test)]
const CLOTHING_PARTS: [&str; 4] = ["上装", "下装", "头饰", "连身装"];

#[cfg(test)]
pub(crate) fn sections(card: &Card) -> Vec<CardSection<'_>> {
    use CardFieldKind::*;
    use CardSectionKind::{Deployments, Scene, Subject, Suspects, Unassigned};

    let mut groups = BTreeMap::<CardSectionKind, Vec<&CardField>>::new();
    for field in &card.fields {
        let group = match (field.kind, field.subject.as_ref()) {
            (Appearance | Clothing | Threat, Some(subject)) => Subject(subject),
            (Appearance | Clothing | Threat, None) => Unassigned,
            (Location | Mobility | Event, _) => Scene,
            (PoliceLocation | Support | Tracker, _) => Deployments,
            _ => Suspects,
        };
        groups.entry(group).or_default().push(field);
    }

    let subject_count = groups
        .keys()
        .filter(|key| matches!(key, Subject(_)))
        .count();

    groups
        .into_iter()
        .map(|(group, fields)| {
            // 方案 V2 §7 / D14：给每行一个语义身份，同文不同角色不会共用动画 ID。
            let tag = match &group {
                Scene => "scene".to_owned(),
                Deployments => "deploy".to_owned(),
                Subject(subject) => format!("subject/{}", subject.label),
                Unassigned => "unassigned".to_owned(),
                Suspects => "suspects".to_owned(),
            };
            let mut lines = match group {
                Scene => scene_lines(&fields),
                Deployments => deployment_lines(&fields),
                Suspects => fields
                    .iter()
                    .map(|field| {
                        let (text, spans) =
                            join_spans(&[(field.value.clone(), field.muted || field.stale)], "");
                        CardLine {
                            key: String::new(),
                            text,
                            age: field.age,
                            spans,
                        }
                    })
                    .collect(),
                Subject(subject) => subject_lines(subject, &fields, subject_count > 1),
                Unassigned => fields
                    .iter()
                    .map(|field| {
                        let phrase = phrase_for(field.kind, &field.value);
                        // 需求 §6.3：归属不明的特征必须显式写成「未归属」，不能默认挂到某人身上。
                        let (text, spans) = join_spans(&[(phrase, field.muted || field.stale)], "");
                        let mut spans = spans;
                        spans.insert(
                            0,
                            CardSpan {
                                text: "未归属：".to_owned(),
                                alert: false,
                                muted: false,
                            },
                        );
                        CardLine {
                            key: String::new(),
                            text: format!("未归属：{text}"),
                            age: field.age,
                            spans,
                        }
                    })
                    .collect(),
            };
            for (index, line) in lines.iter_mut().enumerate() {
                if line.key.is_empty() {
                    line.key = format!("{tag}#{index}");
                }
            }
            // 标题区（`Phase`/`Visual`/`Search`）由 `Card.heading` 单独画，这里不再重复。
            // 时间桶只给现场与警方行动两段（位置 / 支援 / 追踪），人物特征不带时间。
            CardSection {
                label: "",
                lines,
                shows_time: matches!(group, Scene | Deployments),
            }
        })
        .filter(|section| !section.lines.is_empty())
        .collect()
}

#[cfg(test)]
fn plain_line(text: &str, age: Option<u32>) -> CardLine {
    CardLine {
        key: String::new(),
        text: text.to_owned(),
        age,
        spans: Vec::new(),
    }
}

#[cfg(test)]
fn phrase_for(kind: CardFieldKind, value: &str) -> String {
    match kind {
        CardFieldKind::Clothing => clothing_phrase(value),
        CardFieldKind::Appearance => appearance_phrase(value),
        _ => value.to_owned(),
    }
}

/// 场景区：位置与载具。
///
/// 方案 V2 §6.4 / D09：位置按「角色槽位」各自保留最新一条——最后目击地点不会
/// 覆盖警方的搜寻范围，方向也不会挤掉地点；载具只和一条地点行合并成
/// 「驾驶黑色轿车」，其余角色各占一行。
#[cfg(test)]
fn scene_lines(fields: &[&CardField]) -> Vec<CardLine> {
    // 方案 V3 §D09：载具按主体各留最新的一条——不同嫌犯各有一辆车时，
    // 不能只留第一条。
    let mut mobility: BTreeMap<&str, &CardField> = BTreeMap::new();
    let mut extras: Vec<CardLine> = Vec::new();
    // 槽位 → 该槽位最新的一条位置事实；顺序沿用 `Card::fields` 的稳定排序。
    let mut best: BTreeMap<&str, &CardField> = BTreeMap::new();
    for field in fields {
        match field.kind {
            CardFieldKind::Mobility => {
                let subject = field.subject.as_ref().map(|subject| subject.id.as_str());
                mobility
                    .entry(subject.unwrap_or(""))
                    .and_modify(|current| {
                        if field.observed_at_us >= current.observed_at_us {
                            *current = field;
                        }
                    })
                    .or_insert(field);
            }
            CardFieldKind::Location => {
                let slot = field.slot.as_str();
                best.entry(slot)
                    .and_modify(|current| {
                        if field.observed_at_us >= current.observed_at_us {
                            *current = field;
                        }
                    })
                    .or_insert(field);
            }
            CardFieldKind::Tracker => {
                extras.push(plain_line(&format!("定位 · {}", field.value), field.age))
            }
            _ => extras.push(plain_line(&field.value, field.age)),
        }
    }
    let mut places: Vec<&CardField> = fields
        .iter()
        .filter(|field| field.kind == CardFieldKind::Location)
        .filter(|field| {
            best.get(field.slot.as_str())
                .is_some_and(|chosen| std::ptr::eq(*chosen, **field))
        })
        .copied()
        .collect();

    let mut vehicles = mobility
        .values()
        .copied()
        .filter(|field| !field.value.trim().is_empty())
        .map(|field| {
            (
                field,
                vehicle_text(&field.value),
                vehicle_spans(&field.value),
            )
        })
        .collect::<Vec<_>>();
    let first_vehicle = if vehicles.is_empty() {
        None
    } else {
        Some(vehicles.remove(0))
    };

    let mut lines = Vec::new();
    // 载具挂在第一条「地点类」角色上（方向/路线行不参与载具组合）。
    let anchor = places
        .iter()
        .position(|field| !matches!(field.slot.as_str(), "travel_direction" | "travel_route"));
    match (anchor, first_vehicle) {
        (Some(index), Some((mob, text, spans))) => {
            let place = places.remove(index);
            lines.push(plain_line(&place.value, place.age));
            // 方案 V2 §6.3 / D01：状态来自事实本身（历史化 / 疑似 / 明确的驾驶关系），
            // 不再拿载具与位置的观察时间互相比较来反推语义。
            let prefix = if mob.stale {
                "最后已知载具："
            } else if mob.muted {
                "疑似载具："
            } else if split_tokens(&mob.value)
                .iter()
                .any(|token| MODE_WORDS.contains(token))
            {
                // 「徒步 / 游泳 / 跳伞」这类移动方式没有驾驶关系，直接读原文。
                ""
            } else {
                "驾驶"
            };
            let full = format!("{prefix}{text}");
            let mut line_spans = vec![CardSpan::plain(prefix)];
            if spans.is_empty() {
                // 整段没有分段（颜色词单独成一个 token）时，补一整段纯文字，
                // 保证「分段拼起来 == 整行文字」这个渲染端不变式仍然成立。
                line_spans.push(CardSpan::plain(text.clone()));
            } else {
                line_spans.extend(spans);
            }
            debug_assert_eq!(
                line_spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>(),
                full
            );
            lines.push(CardLine {
                key: String::new(),
                text: full,
                age: mob.age,
                spans: line_spans,
            });
        }
        (_, Some((mob, text, spans))) => lines.push(CardLine {
            key: String::new(),
            text,
            age: mob.age,
            spans,
        }),
        _ => {}
    }
    // 其它主体的载具各占一行（方案 V3 §D09）。
    for (mob, text, spans) in vehicles {
        lines.push(CardLine {
            key: String::new(),
            text,
            age: mob.age,
            spans,
        });
    }
    for place in places {
        lines.push(plain_line(&place.value, place.age));
    }
    lines.extend(extras);
    lines
}

/// 载具显示文字：颜色与型号直接粘成「蓝色轿车」，带移动方式词时保留原样。
#[cfg(test)]
fn vehicle_text(value: &str) -> String {
    let tokens = split_tokens(value);
    if tokens.len() <= 1 || tokens.iter().any(|token| MODE_WORDS.contains(token)) {
        return value.trim().to_owned();
    }
    tokens.concat()
}

/// 载具分段：第一段（颜色）用强调色，其余平色；分段拼起来必须等于显示文字。
#[cfg(test)]
fn vehicle_spans(value: &str) -> Vec<CardSpan> {
    let tokens = split_tokens(value);
    if tokens.len() <= 1 || tokens.iter().any(|token| MODE_WORDS.contains(token)) {
        return Vec::new();
    }
    let mut spans = vec![CardSpan {
        text: tokens[0].to_owned(),
        alert: true,
        muted: false,
    }];
    let rest = tokens[1..].concat();
    if !rest.is_empty() {
        spans.push(CardSpan::plain(rest));
    }
    spans
}

/// 警方行动区：同一时刻通报的部署点连成一行，支援单位并成一句「空中一号在途、特警已到场」。
#[cfg(test)]
fn deployment_lines(fields: &[&CardField]) -> Vec<CardLine> {
    let mut lines: Vec<CardLine> = Vec::new();
    let mut support: Vec<(Option<u32>, String)> = Vec::new();
    for field in fields {
        match field.kind {
            CardFieldKind::Support => support.push((field.age, support_phrase(&field.value))),
            _ => {
                // 同一条通报里的多个部署点（搜寻范围 / 路障 / 封路）连成一行。
                let merged = lines
                    .last_mut()
                    .filter(|line| line.age == field.age && line.spans.is_empty());
                match merged {
                    Some(line) => {
                        line.text.push_str(" / ");
                        line.text.push_str(&field.value);
                    }
                    None => lines.push(plain_line(&field.value, field.age)),
                }
            }
        }
    }
    // 方案 V2 §6.7 / D06：每个单位、每个阶段各自一行、各自一个时钟，不合并成
    // 一句再取最小年龄（那会让「刚到场」和「两分钟前在途」看起来一样新）。
    for (age, text) in support {
        lines.push(CardLine {
            key: String::new(),
            text,
            age,
            spans: Vec::new(),
        });
    }
    lines
}

/// 单个嫌犯的情报：外貌一行、衣着一行、威胁一行，前面可选一行姓名。
#[cfg(test)]
fn subject_lines(
    subject: &super::CardSubject,
    fields: &[&CardField],
    show_header: bool,
) -> Vec<CardLine> {
    let mut lines = Vec::new();
    if show_header {
        lines.push(plain_line(&subject.label, None));
    }
    let mut appearance: Vec<(String, bool)> = Vec::new();
    let mut appearance_age: Option<u32> = None;
    let mut clothing: Vec<(String, bool)> = Vec::new();
    let mut clothing_age: Option<u32> = None;
    for field in fields {
        match field.kind {
            CardFieldKind::Appearance => {
                // 需求 §7.2：外貌读成一句「一名白人男性，短发，金色」，不再一条一行。
                let text = appearance_phrase(&field.value);
                if !text.is_empty() {
                    let repeated = appearance.last().is_some_and(|(last, _)| *last == text);
                    if !repeated {
                        appearance.push((text, field.muted));
                    }
                    appearance_age = match (appearance_age, field.age) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (None, b) => b,
                        (a, None) => a,
                    };
                }
            }
            CardFieldKind::Clothing => {
                let text = clothing_phrase(&field.value);
                if !text.is_empty() {
                    clothing.push((text, field.muted));
                    clothing_age = match (clothing_age, field.age) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (None, b) => b,
                        (a, None) => a,
                    };
                }
            }
            CardFieldKind::Threat => {
                let text = field.value.trim();
                if !text.is_empty() {
                    let (text, spans) = join_spans(&[(text.to_owned(), field.muted)], "");
                    lines.push(CardLine {
                        key: String::new(),
                        text,
                        age: field.age,
                        spans,
                    });
                }
            }
            _ => {}
        }
    }
    if !appearance.is_empty() {
        let (text, spans) = join_spans(&appearance, "，");
        lines.push(CardLine {
            key: String::new(),
            text,
            age: appearance_age,
            spans,
        });
    }
    if !clothing.is_empty() {
        let (text, spans) = join_spans(&clothing, "、");
        lines.push(CardLine {
            key: String::new(),
            text,
            age: clothing_age,
            spans,
        });
    }
    lines
}

/// 衣着：丢掉「上装/下装/头饰/连身装」这种段名，颜色与类型直接粘成「黑色夹克」。
#[cfg(test)]
fn clothing_phrase(value: &str) -> String {
    let tokens = split_tokens(value);
    let mut kept: Vec<&str> = tokens
        .into_iter()
        .filter(|token| !CLOTHING_PARTS.contains(token))
        .collect();
    if kept.is_empty() {
        return value.trim().to_owned();
    }
    if kept.len() == 1 {
        return kept.remove(0).to_owned();
    }
    kept.concat()
}

/// 外貌：需求 §6.2 要求「男性 · 高个子 · 短发」读成「高个子男性，短发」——
/// 体貌/身高词先和性别连成一个名词短语，其余特征再用逗号接在后面。
#[cfg(test)]
fn appearance_phrase(value: &str) -> String {
    const BUILD_WORDS: [&str; 9] = [
        "高个子",
        "中等身材",
        "矮个子",
        "健壮",
        "强壮",
        "瘦削",
        "瘦弱",
        "偏瘦",
        "肥胖",
    ];
    let tokens = split_tokens(value);
    if tokens.len() <= 1 {
        return value.trim().to_owned();
    }
    let gender = tokens
        .iter()
        .position(|token| token.contains('男') || token.contains('女'));
    let build = tokens.iter().position(|token| BUILD_WORDS.contains(token));
    // 只有「体貌 + 性别」同时出现才重排成「高个子男性」；否则保持原始顺序。
    if gender.is_none() || build.is_none() {
        return tokens.join("，");
    }
    let mut head = String::new();
    let mut rest: Vec<&str> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if Some(index) == build || Some(index) == gender {
            head.push_str(token);
        } else {
            rest.push(token);
        }
    }
    if head.is_empty() {
        return tokens.join("，");
    }
    let mut out: Vec<&str> = vec![head.as_str()];
    out.extend(rest);
    out.join("，")
}

/// 支援单位：去掉「 · 」分隔，「空中一号 · 返航中」读成「空中一号返航中」。
#[cfg(test)]
fn support_phrase(value: &str) -> String {
    value.split(" · ").collect::<Vec<_>>().join("")
}

/// 把若干片段拼成一行：文字用分隔符连接，同时给出逐段 span，
/// 让渲染端能给「未确认」的片段单独上色（需求 §7.6）。
#[cfg(test)]
fn join_spans(parts: &[(String, bool)], separator: &str) -> (String, Vec<CardSpan>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for (index, (part, muted)) in parts.iter().enumerate() {
        if index > 0 {
            text.push_str(separator);
            spans.push(CardSpan::plain(separator));
        }
        text.push_str(part);
        spans.push(CardSpan {
            text: part.clone(),
            alert: false,
            muted: *muted,
        });
    }
    (text, spans)
}

#[cfg(test)]
fn split_tokens(value: &str) -> Vec<&str> {
    value
        .split(" · ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// 方案 V3 §07：结构化组合（FactView → DisplayCard）
//
// 上面的组合器吃的是「一条事实一行」的扁平文本；这一段吃的是 `FactView`——
// 结构化的事实视图。它按方案 §07.1 的固定顺序（标题 → 重大事件 → 现场 → 威胁 →
// 人物 → 警方行动 → 追踪）产出显示模型，并且按 §07.8 决定哪一行带时间列：
// 只有位置、警力、追踪带时间，载具、外貌、衣着、人数、身份、威胁都不带。
// ---------------------------------------------------------------------------

use super::display_model::{
    BlockKind, DisplayBlock, DisplayCard, DisplayHeading, DisplayLine, DisplayPerson, DisplaySpan,
    DisplayTime, Layout, TimeKind, Tone,
};
use super::fact_view::{Certainty, FactView};

/// 卡头：文字、语气、最后一次有效通报时间。
#[allow(dead_code)]
pub(crate) struct Heading {
    pub text: String,
    pub tone: Tone,
    /// 整卡最后一次有效通报时间（用于卡片右上角整体更新时间/诊断）。
    pub last_report_at: Option<f64>,
    /// 标题所对应事件自己的时间（V5 P14）：不被后来补充的外貌/载具事实刷新。
    pub headline_at: Option<f64>,
    /// 标题状态自己下一次新鲜/历史边界变化的音频时刻。
    pub next_change_at: Option<f64>,
    /// 只是兜底的中性标题（「警情动态」）：卡上又没有正文块时整张卡不该显示。
    pub neutral: bool,
}

/// 时间列：桶好的文字 + 它指向的时刻。
#[allow(dead_code)]
fn time_of(reference_at: f64, now: f64, kind: TimeKind) -> DisplayTime {
    DisplayTime {
        reference_at,
        kind,
        bucket_text: lifecycle::format_age((now - reference_at).max(0.0)),
    }
}

/// 一条事实 → 一个片段。语气由确定度与生命周期决定，修订号跟着事实走。
///
/// U04：带组件的事实按组件内容算修订号（组件身份 + 组件修订号），
/// 时钟刷新、重新通报同样内容、老化都不变；没有组件的事实继续用事实修订号。
#[allow(dead_code)]
fn span_of(view: &FactView, text: &str, id: String, tone: Tone) -> DisplaySpan {
    let (component, component_revision) = match view.whole_component_scope() {
        Some((component, revision)) => (component, revision),
        None => (String::new(), 0),
    };
    DisplaySpan {
        id,
        fact_refs: vec![view.fact_id()],
        text: text.to_owned(),
        tone,
        freshness: view.freshness,
        certainty: view.certainty_profile.evidence,
        semantic_revision: view.revision,
        component,
        component_revision,
        last_changed_at: view.last_changed_at,
    }
}

/// 一条只由某些组件决定的片段（U04）：带上实际组件身份与该组件的修订号。
#[allow(dead_code)]
fn span_of_scope(
    view: &FactView,
    components: &[&str],
    text: &str,
    id: String,
    tone: Tone,
) -> DisplaySpan {
    let mut span = span_of(view, text, id, tone);
    if let Some((component, revision)) = view.component_scope(components) {
        span.component = component;
        span.component_revision = revision;
    } else {
        span.component = components.join("+");
        span.component_revision = 0;
    }
    span
}

/// 一行里的一个片段：来自哪条事实、覆盖哪些组件（空 = 整条事实级）。
struct SpanPiece<'a> {
    view: &'a FactView,
    text: String,
    tone: Tone,
    components: Option<&'static [&'static str]>,
}

/// 多事实、多组件片段拼成一行（U03/U04）：每个片段回溯自己的事实，
/// 动画键用自己组件的身份与修订号。
#[allow(dead_code)]
fn line_of_pieces(
    id: String,
    age_view: &FactView,
    pieces: Vec<SpanPiece<'_>>,
    priority: u8,
    time: Option<DisplayTime>,
) -> Option<DisplayLine> {
    if pieces.is_empty() {
        return None;
    }
    let spans = pieces
        .into_iter()
        .enumerate()
        .map(|(index, piece)| {
            let span_id = format!("{}/{}/s{index}", piece.view.fact_id(), piece.view.slot);
            match piece.components {
                Some(components) => {
                    span_of_scope(piece.view, components, &piece.text, span_id, piece.tone)
                }
                None => span_of(piece.view, &piece.text, span_id, piece.tone),
            }
        })
        .collect();
    Some(DisplayLine {
        id,
        spans,
        time,
        age: age_view.age_seconds,
        priority,
    })
}

/// 一行 = 一个或多个片段。`parts` 为空时用事实本身的一句话。
#[allow(dead_code)]
fn line_of(
    view: &FactView,
    id: String,
    parts: &[(String, Tone)],
    priority: u8,
    time: Option<DisplayTime>,
) -> DisplayLine {
    let spans = parts
        .iter()
        .enumerate()
        // §04.2 / E12：片段 ID 由「事实 + 槽位 + 本事实内部的序号」组成，
        // 前面插入别的行不会把它改掉（位置序号会）。
        .map(|(index, (text, tone))| {
            span_of(
                view,
                text,
                format!("{}/{}/s{index}", view.fact_id(), view.slot),
                *tone,
            )
        })
        .collect::<Vec<_>>();
    DisplayLine {
        id,
        spans,
        time,
        age: view.age_seconds,
        priority,
    }
}

/// 组装一行；没有任何可显示文字时返回 `None`。
///
/// 方案 V4 §5.4：允许 `FactView.text` 为空（结构化字段才是事实本体），但最终
/// 卡面上不允许出现空行。
#[allow(dead_code)]
fn try_line(
    view: &FactView,
    id: String,
    parts: &[(String, Tone)],
    priority: u8,
    time: Option<DisplayTime>,
) -> Option<DisplayLine> {
    let parts: Vec<(String, Tone)> = parts
        .iter()
        .filter(|(text, _)| !text.trim().is_empty())
        .cloned()
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(line_of(view, id, &parts, priority, time))
}

/// 一条事实的显示文字：中文投影为空时，用已经核实过的结构化字段兜底。
///
/// 兜底只拼「上游确实说过」的字段，不做猜测：威胁没有 label/weapon 时宁可
/// 返回空（那一行不出现），也不编一句「疑似持械」。
#[allow(dead_code)]
pub(super) fn fact_text(view: &FactView) -> String {
    // 威胁不看上游塞进 `label` 的中文：同一句「确认持械」既可能是警方确认，
    // 也可能是目击者转述，只有来源和确定度能区分（§7.4 / E07）。
    if view.kind == CardFieldKind::Threat {
        return threat_view(view).0;
    }
    // A13：普通位置自然老化后改成「最后已知位置：…」；搜寻区域、部署点、
    // 历史位置等其它地点槽位有各自的语义，不在这里统一加前缀。
    // 监控发现的行已经自带「监控曾发现：」角色（§7.2），老化后不再套一层。
    if view.kind == CardFieldKind::Location && view.slot == "known" && dimmed(view) {
        let text = view.text.trim();
        if !text.is_empty() {
            return if text.starts_with("最后已知位置") || text.starts_with("监控曾发现")
            {
                text.to_owned()
            } else {
                format!("最后已知位置：{text}")
            };
        }
    }
    // 载具与衣着由结构化字段拼（去重、不机械加点）；拼不出来才退回中文投影。
    if matches!(view.kind, CardFieldKind::Mobility | CardFieldKind::Clothing) {
        let structured = match view.kind {
            CardFieldKind::Mobility => vehicle_fact_text(view),
            _ => person_text(view),
        };
        if !structured.trim().is_empty() {
            return structured;
        }
    }
    let text = view.text.trim();
    if !text.is_empty() {
        return text.to_owned();
    }
    match view.kind {
        CardFieldKind::Mobility => vehicle_fact_text(view),
        CardFieldKind::Clothing | CardFieldKind::Appearance => person_text(view),
        _ => String::new(),
    }
}

/// 这条事实现在是否该按「历史」说话。
///
/// 两个来源都要算：报告自己说的时态（`timeScope = historical`）以及事实已经
/// 老化到 Stale/Historical（方案 V4 §07.2 / E03）。只看前者会让「三分钟前的
/// 载具」继续用现在时说话。
fn dimmed(view: &FactView) -> bool {
    view.is_historical() || view.freshness.dimmed()
}

/// 威胁的读法与颜色（方案 V4 §07.5 / E07 / E08）。
///
/// 先看是否明确否定，再看来源与两个确定度：只有警方确认才写「确认持械」，
/// 目击者的话永远是「目击者报告…」，其余按疑似处理——不能因为 label 里出现
/// 「武器」两个字就把标题和整行染成红。
fn threat_view(view: &FactView) -> (String, Tone) {
    let raw = [
        view.value("label"),
        view.value("weaponLabel"),
        view.value("weapon"),
        view.value("description"),
    ]
    .into_iter()
    .flatten()
    .collect::<String>();
    let negated = view.value("armed") == Some("false")
        || raw.contains("未发现")
        || raw.contains("未持械")
        || raw.contains("无武器");
    let source = super::report_source(view.evidence_source.as_str());
    let confirmed = view.value("certainty") == Some("confirmed")
        || view.certainty_profile.evidence == crate::police_status::fact_view::Certainty::Confirmed;
    let witness = matches!(
        source,
        super::ReportSource::Witness | super::ReportSource::Monitor
    );
    let heavy = ["重武", "RPG", "榴弹", "爆炸", "手雷", "燃烧瓶"]
        .iter()
        .any(|word| raw.contains(word));
    let (text, tone) = if negated {
        ("未发现武器".to_owned(), Tone::Secondary)
    } else if witness {
        // 监控与目击者是两种来源，不能都写成「目击者报告」。
        let who = if matches!(source, super::ReportSource::Monitor) {
            "监控报告"
        } else {
            "目击者报告"
        };
        (
            if confirmed {
                format!("{who}持械")
            } else {
                format!("{who}疑似持械")
            },
            Tone::ThreatPossible,
        )
    } else if confirmed
        && !view.certainty_profile.is_possible()
        && matches!(source, super::ReportSource::Police)
    {
        // 只有确认过才允许写「重武装」；疑似命中「重武」词表仍是疑似。
        if heavy {
            ("重武装嫌犯".to_owned(), Tone::ThreatConfirmed)
        } else {
            ("确认持械".to_owned(), Tone::ThreatConfirmed)
        }
    } else if confirmed {
        // 来源不明（或不是警方）但确定度是 confirmed：不能冒充警方确认，
        // 也不能一律降成「疑似」——通报渠道只是通报，内容仍是持械。
        if heavy {
            ("通报重武装".to_owned(), Tone::ThreatPossible)
        } else {
            ("通报持械".to_owned(), Tone::ThreatPossible)
        }
    } else if view.certainty_profile.is_possible() || heavy {
        // 没有确认的重型武器报告只能停在疑似，颜色跟着降。
        ("疑似持械".to_owned(), Tone::ThreatPossible)
    } else {
        // 来源不明但有明确报告：保守写「通报持械」，不冒充警方结论。
        ("通报持械".to_owned(), Tone::ThreatPossible)
    };
    if dimmed(view) {
        return (text, Tone::ThreatHistorical);
    }
    (text, tone)
}

/// `suspects` 事实的读法（方案 V4 §07.3 / E05）。
///
/// 人数、身份、分散都来自结构化字段；没有明确数字时只说「多名」，不推断两人。
fn suspects_text(view: &FactView) -> Option<String> {
    let state = view.value("state").unwrap_or_default();
    let count = view
        .value("count")
        .and_then(|count| count.parse::<u8>().ok())
        .filter(|count| *count > 1);
    let text = match state {
        "multiple" => Some(
            count
                .map(|count| format!("{count}名嫌犯"))
                .unwrap_or_else(|| "多名嫌犯".to_owned()),
        ),
        "identified" => Some("身份已确认".to_owned()),
        "split" => Some(if dimmed(view) {
            // §07.3：超过 60 秒写「最后通报：嫌犯已分散」。
            "最后通报：嫌犯已分散".to_owned()
        } else {
            "嫌犯已分散".to_owned()
        }),
        _ => None,
    }?;
    let note = view
        .value("label")
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(str::to_owned);
    Some(match note {
        Some(note) if !text.contains(&note) => format!("{text} · {note}"),
        _ => text,
    })
}

/// 位置行的优先级：确定的当前地点最前，历史地点靠后。
#[allow(dead_code)]
fn location_priority(view: &FactView) -> u8 {
    match view.slot.as_str() {
        "known" => 0,
        "historical" => 2,
        _ => 1,
    }
}

/// 这条事实报的方向（`values.direction`），没有方向返回 `None`。
fn direction_of(view: &FactView) -> Option<&str> {
    view.value("direction")
        .map(str::trim)
        .filter(|direction| !direction.is_empty())
}

/// 现场块：位置一行、载具一行。方向不跟载具硬拼（§07.2：只有同主体、同一移动
/// 关系且来源与时间相容才组合），否则分开写。
const MOBILITY_TEXT_COMPONENTS: &[&str] = &[
    "mode",
    "model",
    "vehicleClass",
    "color",
    "modifier",
    "era",
    "action",
];
const COLOR_TEXT_COMPONENTS: &[&str] = &["color"];
const MODEL_TEXT_COMPONENTS: &[&str] = &["model"];
const ERA_TEXT_COMPONENTS: &[&str] = &["era"];
const CLASS_TEXT_COMPONENTS: &[&str] = &["vehicleClass"];
const MODE_TEXT_COMPONENTS: &[&str] = &["mode"];
const MODIFIER_TEXT_COMPONENTS: &[&str] = &["modifier"];
const ACTION_TEXT_COMPONENTS: &[&str] = &["action"];
const VEHICLE_PREFIX_COMPONENTS: &[&str] = &["mode", "model", "vehicleClass"];
const LOCATION_TEXT_COMPONENTS: &[&str] = &["place", "direction"];

/// U03：两条事实是否可被认定为同一份报告里的组合关系。
///
/// 必须同明确主体、有可信报告关系（同一播报实例或同一 `reportOccurrence`）、
/// 同一轮通报时间，并且时态、确定程度、转述/执行与来源相容；空主体、空来源
/// 或仅「碰巧同一秒」都不算。
fn same_report(left: &FactView, right: &FactView) -> bool {
    if left.subject_id.is_empty() || left.subject_id != right.subject_id {
        return false;
    }
    let shared_source = !left.report_source.is_empty() && left.report_source == right.report_source;
    let shared_occurrence = match (
        left.value("reportOccurrence"),
        right.value("reportOccurrence"),
    ) {
        (Some(a), Some(b)) => {
            let a = a.trim();
            let b = b.trim();
            !a.is_empty() && a == b
        }
        _ => false,
    };
    if !(shared_source || shared_occurrence) {
        return false;
    }
    left.last_reported_at == right.last_reported_at
        && report_scope(left) == report_scope(right)
        && left.is_possible() == right.is_possible()
        && left.reported == right.reported
        && (left.evidence_source.is_empty()
            || right.evidence_source.is_empty()
            || left.evidence_source == right.evidence_source)
}

fn report_scope(view: &FactView) -> &str {
    let scope = view.time_scope.trim();
    if scope.is_empty() {
        "current"
    } else {
        scope
    }
}

fn scene_lines_fact(views: &[&FactView], now: f64) -> Vec<DisplayLine> {
    let mut lines = Vec::new();
    // 空主体的事实没有可配对的身份，每条各自成行（用事实 ID 隔离，避免合并）。
    let subject_key = |view: &FactView| -> String {
        if view.subject_id.is_empty() {
            view.fact_id()
        } else {
            view.subject_id.clone()
        }
    };
    // 位置：同一主体同一槽位只留最新一条。
    let mut places: BTreeMap<(String, String), &FactView> = BTreeMap::new();
    let mut vehicles: BTreeMap<String, &FactView> = BTreeMap::new();
    for view in views {
        match view.kind {
            CardFieldKind::Location => {
                places
                    .entry((subject_key(view), view.slot.clone()))
                    .and_modify(|current| {
                        if view.observed_at >= current.observed_at {
                            *current = view;
                        }
                    })
                    .or_insert(view);
            }
            CardFieldKind::Mobility => {
                vehicles
                    .entry(subject_key(view))
                    .and_modify(|current| {
                        if view.observed_at >= current.observed_at {
                            *current = view;
                        }
                    })
                    .or_insert(view);
            }
            _ => {}
        }
    }
    let mut ordered: Vec<&FactView> = places.values().copied().collect();
    ordered.sort_by(|left, right| {
        location_priority(left)
            .cmp(&location_priority(right))
            .then_with(|| left.observed_at.total_cmp(&right.observed_at))
    });
    // §07.2：两名以上明确目标时，每条现场行都带主体名；单人已明确时不重复。
    let mut subjects: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for view in views {
        if !view.subject_id.is_empty() {
            subjects.insert(view.subject_id.as_str());
        }
    }
    let multi_subject = subjects.len() > 1;
    let subject_tag = |view: &FactView| -> Option<String> {
        if !multi_subject || view.subject_id.is_empty() {
            return None;
        }
        view.subject
            .as_ref()
            .map(|subject| subject.label.trim().to_owned())
            .filter(|label| !label.is_empty())
            .map(|label| format!("{label}："))
    };
    // §07.2 / E10：同一主体、同一轮报告、两边都还新鲜时，方向并进载具同一行
    //（`红色经典跑车 · 向北行驶`）。任一条过期、主体不明或报告时间不一致就分开写，
    // 宁可两行也不把别人的方向按到这辆车上。
    let mut paired: BTreeMap<String, &FactView> = BTreeMap::new();
    let mut consumed: Vec<&FactView> = Vec::new();
    for (vehicle_key, vehicle) in &vehicles {
        if dimmed(vehicle) {
            continue;
        }
        let candidate = ordered.iter().find(|other| {
            !consumed.iter().any(|used| std::ptr::eq(*used, **other))
                // 只有嫌犯的行驶方向（travel_direction 槽位）能并进载具行。
                // 案发地、警方部署点等地点自带 direction 时，那是地点自身的
                // 方位；整行被吃掉就等于把「事发地」从卡面删掉。
                && other.slot == "travel_direction"
                && direction_of(other).is_some()
                && same_report(vehicle, other)
                && !dimmed(other)
                // 方向有自己的组件时钟（§04.2 / E12）：方向过期后单独写
                // 「最后通报向北」，不会因为车型还在就把旧方向说成现在时。
                && !other.component_dimmed("direction")
                && (other.observed_at - vehicle.observed_at).abs() <= 1.0
        });
        if let Some(direction) = candidate {
            consumed.push(direction);
            paired.insert(vehicle_key.clone(), direction);
        }
    }
    for view in ordered
        .iter()
        .filter(|view| !consumed.iter().any(|used| std::ptr::eq(*used, **view)))
    {
        // §07.2 / E03：方向过期后写「最后通报向北」，不再用现在时。
        let text = match direction_of(view) {
            Some(direction) if dimmed(view) || view.component_dimmed("direction") => {
                format!("最后通报{}", super::normalize_direction(direction))
            }
            _ => fact_text(view),
        };
        let components: &'static [&'static str] =
            match (direction_of(view).is_some(), view.value("place").is_some()) {
                (true, true) => LOCATION_TEXT_COMPONENTS,
                (true, false) => &["direction"],
                _ => &["place"],
            };
        let mut pieces: Vec<SpanPiece> = Vec::new();
        if let Some(tag) = subject_tag(view) {
            pieces.push(SpanPiece {
                view,
                text: tag,
                tone: Tone::Secondary,
                components: Some(&["subject"]),
            });
        }
        pieces.push(SpanPiece {
            view,
            text,
            tone: tone_for(view),
            components: Some(components),
        });
        if let Some(line) = line_of_pieces(
            format!("scene/loc/{}/{}", subject_key(view), view.slot),
            view,
            pieces,
            location_priority(view),
            Some(time_of(view.observed_at, now, TimeKind::LastObservation)),
        ) {
            lines.push(line);
        }
    }
    for (vehicle_key, view) in &vehicles {
        let (prefix, tone) = vehicle_prefix(view);
        let mut pieces: Vec<SpanPiece> = Vec::new();
        if let Some(tag) = subject_tag(view) {
            pieces.push(SpanPiece {
                view,
                text: tag,
                tone: Tone::Secondary,
                components: Some(&["subject"]),
            });
        }
        if !prefix.is_empty() {
            pieces.push(SpanPiece {
                view,
                text: prefix,
                tone,
                components: Some(VEHICLE_PREFIX_COMPONENTS),
            });
        }
        // A13：车型、颜色、修饰、年代、动作各自成段。以前整段都挂
        // `MOBILITY_TEXT_COMPONENTS`，只改颜色也会把车型一起当成高亮对象。
        for (text, components) in vehicle_text_pieces(view) {
            pieces.push(SpanPiece {
                view,
                text,
                tone,
                components: Some(components),
            });
        }
        let mut id = format!("scene/veh/{vehicle_key}");
        if let Some(direction) = paired.get(vehicle_key) {
            if let Some(word) = direction_of(direction) {
                pieces.push(SpanPiece {
                    view,
                    text: " · ".to_owned(),
                    tone: Tone::Secondary,
                    components: Some(&["separator"]),
                });
                let walking = matches!(view.value("mode"), Some("foot" | "on_foot"));
                pieces.push(SpanPiece {
                    view: direction,
                    text: format!(
                        "{}{}",
                        super::normalize_direction(word),
                        if walking { "移动" } else { "行驶" }
                    ),
                    tone: tone_for(direction),
                    components: Some(&["direction"]),
                });
                id = format!("scene/veh/{vehicle_key}/dir");
            }
        }
        if let Some(line) = line_of_pieces(
            id, view, pieces, 1,
            // §07.8：载具默认不显示时间（颜色、型号、方向都不带时间）。
            None,
        ) {
            lines.push(line);
        }
    }
    lines
}

/// 移动方式的读法（与 `field_text` 的词表一致）。
fn mode_word(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "foot" | "on_foot" => "徒步",
        "vehicle" | "car" => "乘车",
        "motorcycle" => "摩托车",
        "bicycle" => "自行车",
        "boat" => "船只",
        "aircraft" | "airborne" => "空中",
        "swimming" => "游泳",
        "parachute" | "parachuting" => "跳伞",
        "train" => "列车",
        _ => return None,
    })
}

/// 载具文本：按结构化字段拼（方案 V3 §07.4）。
///
/// 型号、颜色、修饰、年代、瞬时动作各自是组件；型号里已经出现的颜色不再重复，
/// 徒步这类没有驾驶关系的移动方式不写「驾驶」。
fn vehicle_fact_text(view: &FactView) -> String {
    vehicle_text_pieces(view)
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// 载具文本按组件切片（A13）：每段带自己的组件身份，颜色改动不会把车型
/// 一起算成变化。拼接结果与 `vehicle_fact_text` 的旧文案逐字一致。
fn vehicle_text_pieces(view: &FactView) -> Vec<(String, &'static [&'static str])> {
    let text =
        |key: &str| -> Option<&str> { view.value(key).filter(|value| !value.trim().is_empty()) };
    let model = text("model");
    // §07.4 / E09：年代是型号的补充，不能顶掉型号；型号已经报出年代时也不重复。
    let era = text("era").filter(|era| !model.is_some_and(|model| model.contains(era)));
    let base: Vec<(String, &'static [&'static str])> = match (model, era) {
        (Some(model), Some(era)) => vec![(format!("{model}（{era}）"), MODEL_TEXT_COMPONENTS)],
        (Some(model), None) => vec![(model.to_owned(), MODEL_TEXT_COMPONENTS)],
        (None, Some(era)) => vec![(era.to_owned(), ERA_TEXT_COMPONENTS)],
        (None, None) => {
            if let Some(class) = text("vehicleClass") {
                vec![(class.to_owned(), CLASS_TEXT_COMPONENTS)]
            } else if let Some(mode) = text("mode").and_then(mode_word) {
                vec![(mode.to_owned(), MODE_TEXT_COMPONENTS)]
            } else if let Some(description) = text("description") {
                vec![(description.to_owned(), MOBILITY_TEXT_COMPONENTS)]
            } else {
                Vec::new()
            }
        }
    };
    let base_text: String = base.iter().map(|(text, _)| text.as_str()).collect();
    // 颜色用显示名优先（`colorLabel` 是「红色」，`colorKey` 可能只是 `red`），
    // 型号里已经带了颜色就不再重复。V6 G09：英文 label/key 经集中枚举表本地化
    //（`brightly colored` → `亮色`）；V7-08：label 未知或为空时回退到 key，
    // 两者都未知不猜色，卡片只显示可确定的车型，原始值仍保留在事实字段中供诊断。
    let color = super::color::resolve_color(text("colorLabel"), text("colorKey"));
    // 车型文本已经包含颜色时不再重复拼色；若车型只含基础色（「蓝色轿车」）
    // 而通报颜色更具体（「深蓝色」），把车型里的基础色替换为具体色，既不丢
    // 修饰也不拼出「深蓝色蓝色轿车」。
    let painted: Vec<(String, &'static [&'static str])> = match color {
        Some(color) if base_text.contains(&color) => base,
        Some(color) => {
            let plain = color
                .strip_prefix('深')
                .or_else(|| color.strip_prefix('浅'))
                .filter(|plain| !plain.is_empty());
            let mut base = base;
            let replaced = plain.is_some_and(|plain| {
                if !base_text.contains(plain) {
                    return false;
                }
                for (text, _) in &mut base {
                    if text.contains(plain) {
                        *text = text.replacen(plain, &color, 1);
                        return true;
                    }
                }
                false
            });
            if replaced {
                base
            } else {
                let mut pieces = vec![(color, COLOR_TEXT_COMPONENTS)];
                pieces.append(&mut base);
                pieces
            }
        }
        None => base,
    };
    let painted_text: String = painted.iter().map(|(text, _)| text.as_str()).collect();
    // 车辆状态与行驶方式不是独立信息段，用「的」接到名字前面，不再用「 · 」切开。
    // §04.2 / E12：`mobility.action` 有自己的时钟（20 秒），收起后这句话就
    // 不再说；车型和颜色还留在卡上，两者不同步是正常的。
    let mut pieces: Vec<(String, &'static [&'static str])> = Vec::new();
    for key in ["modifier", "movementDetail"] {
        if key == "movementDetail" && !view.component_visible("action") {
            continue;
        }
        let Some(value) = text(key) else {
            continue;
        };
        if painted_text.contains(value) || pieces.iter().any(|(existing, _)| existing == value) {
            continue;
        }
        let components = if key == "movementDetail" {
            ACTION_TEXT_COMPONENTS
        } else {
            MODIFIER_TEXT_COMPONENTS
        };
        pieces.push((value.to_owned(), components));
    }
    if pieces.is_empty() {
        return painted;
    }
    if painted.is_empty() {
        return pieces;
    }
    if let Some(last) = pieces.last_mut() {
        last.0.push('的');
    }
    pieces.append(&mut painted.clone());
    pieces
}

/// 载具前缀：历史、疑似、以及「有没有驾驶关系」都由结构化字段决定。
fn vehicle_prefix(view: &FactView) -> (String, Tone) {
    let mode = view.value("mode").unwrap_or_default();
    let walking = matches!(
        mode,
        "foot" | "on_foot" | "swimming" | "parachute" | "parachuting"
    );
    // 有没有具体的车：只有型号或车型才算「载具」，只有移动方式（乘车、摩托车、
    // 空中）时说「驾驶乘车」这种半截话。
    let has_vehicle = view.value("model").is_some() || view.value("vehicleClass").is_some();
    if dimmed(view) {
        if view.is_possible() {
            // 历史 + 疑似都要保留：不能降级成确定的「最后已知载具」。
            return (
                if has_vehicle {
                    "此前通报的疑似载具："
                } else {
                    "此前通报的疑似移动方式："
                }
                .to_owned(),
                Tone::Uncertain,
            );
        }
        // §07.2：历史载具写「最后已知载具」，只有移动方式时写「最后已知移动方式」。
        return if has_vehicle {
            ("最后已知载具：".to_owned(), Tone::Historical)
        } else {
            ("最后已知移动方式：".to_owned(), Tone::Historical)
        };
    }
    if view.is_possible() {
        return (
            if has_vehicle {
                "疑似载具："
            } else {
                "疑似移动方式："
            }
            .to_owned(),
            Tone::Uncertain,
        );
    }
    // 只有警方现场观察到的载具才写成「驾驶」。来源不明/转述
    // （reported、source=unknown、dispatch、witness 转述）只能说通报载具。
    let source = view.evidence_source.as_str();
    let confirmed_observation = !view.reported
        && view.action_phase != "reported"
        && matches!(
            source,
            "" | "officer" | "police" | "unit" | "swat" | "patrol" | "deputy"
        );
    match mode {
        _ if walking => (String::new(), Tone::Primary),
        "car" | "vehicle" | "truck" | "bus" | "motorcycle" | "boat" | "aircraft" | "train" => {
            if !has_vehicle {
                // 只有移动方式：直接说「乘车」「摩托车」，不写「驾驶」。
                (String::new(), Tone::Primary)
            } else if confirmed_observation {
                ("驾驶".to_owned(), Tone::Primary)
            } else {
                ("通报载具：".to_owned(), Tone::Primary)
            }
        }
        _ => (String::new(), Tone::Primary),
    }
}

/// 语气：确定度优先，其次是类别。
#[allow(dead_code)]
fn tone_for(view: &FactView) -> Tone {
    if dimmed(view) {
        return Tone::Historical;
    }
    if view.is_possible() {
        return Tone::Uncertain;
    }
    match view.kind {
        CardFieldKind::Threat => threat_view(view).1,
        CardFieldKind::Support | CardFieldKind::PoliceLocation => Tone::PoliceAction,
        CardFieldKind::Tracker => Tone::Tracker,
        _ => Tone::Primary,
    }
}

/// 给历史化文字加一次「上次通报：」前缀；已经带历史前缀的保持原样。
///
/// 统一入口同时服务标题（`heading` 的 `stale`）和正文行（`aged_line`），
/// 防止任何调用方把「上次通报：上次通报：…」拼出来。
fn with_historical_prefix(text: &str) -> String {
    if text.starts_with("上次通报") || text.starts_with("最后通报") || text.starts_with("最后已知")
    {
        return text.to_owned();
    }
    // 「警力部署点：贝尔岬」老化后如果直接套前缀会变成两个冒号；角色与
    // 地点改用括号连接。
    if let Some((label, rest)) = text.split_once('：') {
        if !label.is_empty() && !rest.is_empty() && !rest.contains('：') {
            return format!("上次通报：{label}（{rest}）");
        }
    }
    format!("上次通报：{text}")
}

/// 过期事实的行内读法（U01）：文字也要历史化，不能只换颜色。
/// 已经带「上次通报 / 最后通报 / 最后已知」前缀的保持原样。
fn aged_line(view: &FactView, text: String, tone: Tone) -> (String, Tone) {
    if !dimmed(view) {
        return (text, tone);
    }
    let text = if view.kind == CardFieldKind::Threat && !text.starts_with("上次通报") {
        // V6 G10：历史威胁统一一个前缀，避免「上次通报：通报持械」重复。
        let rest = text.strip_prefix("通报").unwrap_or(text.as_str());
        with_historical_prefix(rest)
    } else {
        with_historical_prefix(&text)
    };
    let tone = match tone {
        Tone::Historical | Tone::ThreatHistorical => tone,
        _ => Tone::Historical,
    };
    (text, tone)
}

/// 人物行的文字：表头已经写了确认过的名字时，不再在下一行重复一遍。
fn person_line_text(view: &FactView, label: &str) -> String {
    let text = person_text(view);
    if let Some(rest) = text.strip_prefix("身份已确认 · ") {
        if rest.trim() == label.trim() {
            return "身份已确认".to_owned();
        }
    }
    text
}

/// 人物块：按主体分组。恰好两个明确主体时用双列网格。
#[allow(dead_code)]
fn people_block(views: &[&FactView], _now: f64) -> Option<DisplayBlock> {
    let mut subjects: BTreeMap<String, Vec<&FactView>> = BTreeMap::new();
    let mut unassigned: Vec<&FactView> = Vec::new();
    // 人数、身份、分散是「全局摘要」，要排在每个人的信息之前（§07.3）。
    let mut suspects: Vec<&FactView> = Vec::new();
    for view in views {
        if view.kind == CardFieldKind::Suspects {
            suspects.push(view);
            continue;
        }
        if !matches!(
            view.kind,
            CardFieldKind::Appearance | CardFieldKind::Clothing | CardFieldKind::Threat
        ) {
            continue;
        }
        if view.subject_id.is_empty() {
            unassigned.push(view);
        } else {
            subjects
                .entry(view.subject_id.clone())
                .or_default()
                .push(view);
        }
    }
    let _ = unassigned;
    if subjects.is_empty() && suspects.is_empty() {
        return None;
    }
    let people_count = subjects.len();
    let mut people = Vec::new();
    let mut lines = Vec::new();
    for view in suspects {
        if let Some(text) = suspects_text(view) {
            if let Some(line) = try_line(
                view,
                format!("people/suspects/{}", view.fact_id()),
                &[(text, tone_for(view))],
                0,
                None,
            ) {
                lines.push(line);
            }
        }
    }
    for (subject_id, facts) in &subjects {
        // §07.3 / E11：称谓由事实层的 `subject.label` 给出（「嫌犯 A」「嫌犯（未具名）」），
        // 不再在渲染端维护一份 `suspect_a → 嫌犯 A` 的对照表。
        let alias = facts
            .iter()
            .find_map(|view| view.subject.as_ref())
            .map(|subject| subject.label.trim().to_owned())
            .filter(|label| !label.is_empty());
        let name = facts
            .iter()
            .find(|view| view.kind == CardFieldKind::Appearance)
            .and_then(|view| view.value("name"))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        // 单人且只有占位称谓时不再单起一行名字；两人以上逐人给名字，否则分不清谁是谁。
        // 名字只出现在一处：要么做人名列（`DisplayPerson.label`），要么做人物行，
        // 不能既当标题又当正文（E11）。
        // 双列必须有人名列；单列时名字就是一条普通人物行（带确定度与语气），
        // 只有多主体且没人名时才用占位称谓当行头，避免几件衣服分不清是谁的。
        let grid = people_count == 2;
        let label = match (name, alias) {
            (Some(name), _) if grid => name,
            (None, Some(alias)) if people_count > 1 => alias,
            _ => String::new(),
        };
        let mut person_lines = Vec::new();
        // 衣着全部过期时只说一句「衣着信息未更新」，不再逐件复述旧颜色（§07.4）。
        let clothing: Vec<&&FactView> = facts
            .iter()
            .filter(|view| view.kind == CardFieldKind::Clothing)
            .collect();
        let clothing_stale = !clothing.is_empty() && clothing.iter().all(|view| dimmed(view));
        // C08：同一明确人物的描述属性自然组合成一句（「30多岁，健壮，白人男性」）。
        // 每个属性保持自己的 FactView 和稳定 span id；只更新变化的属性会涨修订号，
        // 其他人的属性或匿名未归属属性不参与组合。
        let mut appearance_attributes: Vec<(&FactView, String, String)> = facts
            .iter()
            .filter_map(|view| {
                if view.kind != CardFieldKind::Appearance {
                    return None;
                }
                let attribute = view.value("attribute")?.trim().to_owned();
                if attribute.is_empty() {
                    return None;
                }
                let text = appearance_attribute_text(view, &attribute)?;
                Some((*view, attribute, text))
            })
            .collect();
        appearance_attributes.sort_by(|left, right| {
            appearance_attribute_rank(&left.1)
                .cmp(&appearance_attribute_rank(&right.1))
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.0.fact_id().cmp(&right.0.fact_id()))
        });
        appearance_attributes.dedup_by(|left, right| left.2 == right.2);
        // 同一人物里属性之间可能互相重复甚至互相矛盾：族裔描述本身已经写了
        // 性别（「白人男性」），再单列一条性别就变成了「男性，白人男性」；族裔与
        // 性别打架时（性别说男性、族裔说拉丁裔女性）两句都留只会自相矛盾。
        // 规则：一条属性文字被另一条包含时，保留信息更全的那条（被包含的删掉，
        // 除非它更新）；性别与族裔互相矛盾时保留更新的那条，同样新时保留族裔。
        let mut dropped = vec![false; appearance_attributes.len()];
        for (index, (_, attribute, text)) in appearance_attributes.iter().enumerate() {
            let text = text.trim();
            if text.is_empty() {
                dropped[index] = true;
                continue;
            }
            let time = appearance_attributes[index].0.observed_at;
            let gender = matches!(attribute.as_str(), "gender" | "sex");
            for (other, (_, other_attribute, other_text)) in
                appearance_attributes.iter().enumerate()
            {
                if other == index {
                    continue;
                }
                let other_text = other_text.trim();
                let other_time = appearance_attributes[other].0.observed_at;
                let other_gender = matches!(other_attribute.as_str(), "gender" | "sex");
                let contained = other_text.len() > text.len() && other_text.contains(text);
                let contradiction = gender != other_gender
                    && (text.contains('男') || text.contains('女'))
                    && (other_text.contains('男') || other_text.contains('女'));
                if contained {
                    // 被包含的短句是冗余：留长的那条；短句本身更新时留短句。
                    if other_time >= time {
                        dropped[index] = true;
                    } else {
                        dropped[other] = true;
                    }
                    continue;
                }
                if contradiction {
                    if time > other_time {
                        dropped[other] = true;
                    } else if other_time > time {
                        dropped[index] = true;
                    } else if gender {
                        dropped[index] = true;
                    } else {
                        dropped[other] = true;
                    }
                }
            }
        }
        let mut dropped_iter = dropped.into_iter();
        appearance_attributes.retain(|_| !dropped_iter.next().unwrap_or(false));
        let combined_appearance_line: String = appearance_attributes
            .iter()
            .enumerate()
            .map(|(index, (_, attribute, text))| {
                let next = appearance_attributes
                    .get(index + 1)
                    .map(|(_, attribute, _)| attribute.as_str());
                format!("{text}{}", appearance_separator(attribute, next))
            })
            .collect();
        for view in facts {
            if clothing_stale && view.kind == CardFieldKind::Clothing {
                continue;
            }
            if view.kind == CardFieldKind::Appearance
                && !view.value("attribute").unwrap_or("").trim().is_empty()
                && appearance_attribute_text(view, view.value("attribute").unwrap_or("")).is_some()
            {
                continue;
            }
            // 无属性兜底事实若已被组合行覆盖（例如合成的「金色」，或历史描述
            // 「一名体型健壮的白人男性」对「30多岁，健壮，白人男性」），不另起
            // 一行重复显示；身份/名字字段仍然保留。
            if view.kind == CardFieldKind::Appearance
                && view.value("attribute").unwrap_or("").trim().is_empty()
                && view.value("name").is_none()
                && view.value("identityConfirmed") != Some("true")
                && view.value("identityCandidate") != Some("true")
                && view.value("known") != Some("true")
            {
                let text = person_text(view);
                if appearance_description_covered(&text, &combined_appearance_line) {
                    continue;
                }
            }
            if let Some(line) = try_line(
                view,
                format!("person/{subject_id}/{}", view.fact_id()),
                &[aged_line(
                    view,
                    person_line_text(view, &label),
                    tone_for(view),
                )],
                person_priority(view),
                None,
            ) {
                person_lines.push(line);
            }
        }
        if !appearance_attributes.is_empty() {
            let mut spans = Vec::new();
            for (index, (view, attribute, text)) in appearance_attributes.iter().enumerate() {
                let next = appearance_attributes
                    .get(index + 1)
                    .map(|(_, attribute, _)| attribute.as_str());
                let separator = appearance_separator(attribute, next);
                let span_text = format!("{text}{separator}");
                let tone = if dimmed(view) {
                    Tone::Historical
                } else {
                    tone_for(view)
                };
                spans.push(span_of(
                    view,
                    &span_text,
                    format!("person/{subject_id}/appearance/{}", view.fact_id()),
                    tone,
                ));
            }
            let line = DisplayLine {
                id: format!("person/{subject_id}/appearance"),
                spans,
                time: None,
                age: appearance_attributes
                    .first()
                    .and_then(|(view, _, _)| view.age_seconds),
                priority: 0,
            };
            person_lines.push(line);
        }
        if clothing_stale {
            if let Some(first) = clothing.first() {
                if let Some(line) = try_line(
                    first,
                    format!("person/{subject_id}/clothing-stale"),
                    &[("衣着信息未更新".to_owned(), Tone::Historical)],
                    1,
                    None,
                ) {
                    person_lines.push(line);
                }
            }
        }
        // 人名列已经写了名字，正文里同名的行就去掉，避免「杰森：/ 杰森」这种重复。
        if !label.is_empty() {
            person_lines.retain(|line| {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>();
                text.trim() != label
            });
        }
        person_lines.sort_by_key(|line| line.priority);
        // §07.3 / E11：不管几个人，都保持「一人一结构」；双列只是排版，不是结构。
        people.push(DisplayPerson {
            subject_id: subject_id.clone(),
            label,
            lines: person_lines,
        });
    }
    // 摘要在前、人物在后：人数与身份先立住，再逐人展开。
    lines.sort_by_key(|line| line.priority);
    Some(DisplayBlock {
        id: "people".to_owned(),
        kind: BlockKind::People,
        // 单人也按「无块名」渲染：主体名由渲染端按人物名单独一行给出，
        // 不能把内部 ID（`suspect_a`）当标签写到界面上。
        label: String::new(),
        priority: 0,
        layout: if people.len() == 2 && people.iter().all(|person| !person.lines.is_empty()) {
            Layout::PeopleGrid
        } else {
            Layout::Rows
        },
        lines,
        people,
    })
}

/// 外貌组合行里相邻两个属性之间的分隔符：发色紧挨发型（「金色短发」），
/// 其余用逗号。
pub(in crate::police_status) fn appearance_separator(
    attribute: &str,
    next: Option<&str>,
) -> &'static str {
    match next {
        None => "",
        Some(next)
            if matches!(attribute, "hair_color" | "hairColor")
                && matches!(next, "hair" | "hairstyle" | "hair_style") =>
        {
            ""
        }
        Some(_) => "，",
    }
}

/// 无属性外貌描述是否已被组合行覆盖（例如「一名体型健壮的白人男性」对
/// 「30多岁，健壮，白人男性，短发」）。去掉口语量词和「的」后，每一段都要
/// 在组合行里出现；只要多出一段（「戴眼镜」）就保留原文，不吞信息。
pub(in crate::police_status) fn appearance_description_covered(
    description: &str,
    combined: &str,
) -> bool {
    let description = description.trim();
    let combined = combined.trim();
    if description.is_empty() || combined.is_empty() {
        return false;
    }
    if description == combined {
        return true;
    }
    let mut rest = description.to_owned();
    for filler in [
        "一名", "一个", "体型", "的", "，", ",", "、", "。", "；", ";",
    ] {
        rest = rest.replace(filler, " ");
    }
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|token| token.chars().count() >= 2 && combined.contains(token))
}

/// 外貌描述属性的中文文本。只读取结构化值，保留原始属性；不把内部 key 当文案。
pub(in crate::police_status) fn appearance_attribute_text(
    view: &FactView,
    attribute: &str,
) -> Option<String> {
    appearance_attribute_text_from(attribute, |key| view.value(key).map(str::to_owned))
}

/// 外貌属性的文本投影，供上游快照构建复用。
pub(in crate::police_status) fn appearance_attribute_text_from(
    attribute: &str,
    value: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let raw = [
        "description",
        "demographics",
        "gender",
        "sex",
        "build",
        "age",
        "height",
        "colorLabel",
        "colorKey",
        "label",
        "value",
        "type",
    ]
    .into_iter()
    .find_map(|key| {
        value(key)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    })
    .or_else(|| match attribute {
        "hair_color" | "hairColor" | "color" => Some("发色".to_owned()),
        "hair" | "hairstyle" | "hair_style" => Some("发型".to_owned()),
        "eye_color" | "eyeColor" | "eyes" => Some("眼睛".to_owned()),
        "facial_hair" | "facialHair" => Some("胡须".to_owned()),
        "build" | "body" | "physique" => Some("体型".to_owned()),
        "age" => Some("年龄".to_owned()),
        "height" => Some("身高".to_owned()),
        "demographics" | "race" | "ethnicity" => Some("族裔".to_owned()),
        _ => None,
    })?;
    // 去掉口语量词前缀：「一名白人男性」→「白人男性」。
    let trimmed = raw.trim();
    let raw = trimmed
        .strip_prefix("一名")
        .or_else(|| trimmed.strip_prefix("一个"))
        .unwrap_or(trimmed)
        .trim()
        .to_owned();
    if raw.is_empty() {
        return None;
    }
    // 原始值若只是内部英文枚举 key，映射成中文；认不出来就回退属性中文 label。
    let mapped = match raw.as_str() {
        "male" | "man" => "男性",
        "female" | "woman" => "女性",
        "caucasian" | "white" => "白人",
        "black"
            if attribute == "hair_color" || attribute == "hairColor" || attribute == "color" =>
        {
            "黑色"
        }
        "black" | "african_american" => "黑人",
        "asian" => "亚裔",
        "hispanic" | "latino" => "拉美裔",
        "athletic" | "muscular" | "strong" => "健壮",
        "slim" | "thin" => "瘦削",
        "heavy" | "stocky" => "敦实",
        "short" => {
            if attribute == "hair" || attribute == "hairstyle" || attribute == "hair_style" {
                "短发"
            } else {
                "矮"
            }
        }
        "long" => {
            if attribute == "hair" || attribute == "hairstyle" || attribute == "hair_style" {
                "长发"
            } else {
                "高"
            }
        }
        "blonde" | "blond" => "金色",
        "brown" => "棕色",
        _ => {
            if raw
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-')
            {
                return match attribute {
                    "age" => Some("年龄不详".to_owned()),
                    "hair_color" | "hairColor" | "color" => Some("发色".to_owned()),
                    "hair" | "hairstyle" | "hair_style" => Some("发型".to_owned()),
                    _ => None,
                };
            }
            return Some(raw);
        }
    };
    Some(mapped.to_owned())
}

/// 外貌自然组合的排序：年龄 → 体型 → 身高 → 性别 → 族裔 → 发色/发型。
pub(in crate::police_status) fn appearance_attribute_rank(attribute: &str) -> u8 {
    match attribute {
        "age" => 10,
        "build" | "body" | "physique" => 20,
        "height" => 25,
        "gender" | "sex" => 30,
        "demographics" | "race" | "ethnicity" => 40,
        "hair_color" | "hairColor" | "color" => 50,
        "hair" | "hairstyle" | "hair_style" => 51,
        "eye_color" | "eyeColor" | "eyes" => 60,
        "facial_hair" | "facialHair" => 61,
        "marking" => 70,
        _ => 80,
    }
}

/// 人物行的文字：衣着按结构化的部位与颜色拼，不再从「上装 · 棕色 · 开衫」反解。
#[allow(dead_code)]
fn person_text(view: &FactView) -> String {
    match view.kind {
        CardFieldKind::Clothing => {
            // §07.4：颜色 + 款式直接连写（「棕色开衫」），不再用「上装 · 棕色 · 开衫」
            // 这种把部位标签当内容的写法；部位本身由行身份承担。
            // V7-08：与载具共用同一个解析入口；label 未知时回退到 key，
            // 两者都未知就省略颜色词，不把未知英文颜色混进中文卡。
            let color =
                super::color::resolve_color(view.value("colorLabel"), view.value("colorKey"));
            let garment = view
                .value("type")
                .or_else(|| view.value("typeKey"))
                .or_else(|| view.value("description"))
                .or_else(|| view.value("label"))
                .map(str::trim)
                .filter(|text| !text.is_empty());
            let pattern = view
                .value("pattern")
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .filter(|text| !garment.is_some_and(|garment| garment.contains(text)));
            let mut text = String::new();
            // 款式文字已经含颜色（如「红色夹克」）时不再前置颜色，避免
            // 「红色红色夹克」重复。
            let color_inside_garment = color
                .as_deref()
                .is_some_and(|color| garment.is_some_and(|garment| garment.contains(color)));
            if let Some(color) = color {
                if !color_inside_garment {
                    text.push_str(&color);
                }
            }
            if let Some(garment) = garment {
                if !text.contains(garment) {
                    text.push_str(garment);
                }
            }
            if let Some(pattern) = pattern {
                if !text.contains(pattern) {
                    text.push('（');
                    text.push_str(pattern);
                    text.push('）');
                }
            }
            if text.is_empty() {
                // 不能再调 `fact_text`：它对衣着也会转到本函数，空字段会来回递归。
                return view.text.trim().to_owned();
            }
            text
        }
        CardFieldKind::Threat => threat_view(view).0,
        _ => fact_text(view),
    }
}

/// 人物行内部优先级：身份 → 外貌 → 衣着 → 威胁。
#[allow(dead_code)]
fn person_priority(view: &FactView) -> u8 {
    match view.kind {
        CardFieldKind::Appearance => 0,
        CardFieldKind::Clothing => 1,
        CardFieldKind::Threat => 2,
        _ => 3,
    }
}

/// 未归属块：没有主体归属的外貌与衣着集中成一块，只写一次「未归属特征」。
#[allow(dead_code)]
fn unassigned_block(views: &[&FactView], _now: f64) -> Option<DisplayBlock> {
    // 威胁不在这里重复：未归属的威胁单独一块（方案 §07.6）。
    let facts: Vec<&FactView> = views
        .iter()
        .copied()
        .filter(|view| {
            view.subject_id.is_empty()
                && matches!(
                    view.kind,
                    CardFieldKind::Appearance | CardFieldKind::Clothing
                )
        })
        .collect();
    if facts.is_empty() {
        return None;
    }
    let lines = facts
        .iter()
        .filter_map(|view| {
            try_line(
                view,
                format!("unassigned/{}", view.fact_id()),
                &[(person_text(view), tone_for(view))],
                person_priority(view),
                None,
            )
        })
        .collect();
    Some(DisplayBlock {
        id: "unassigned".to_owned(),
        kind: BlockKind::Unassigned,
        label: "未归属特征".to_owned(),
        priority: 1,
        layout: Layout::Rows,
        lines,
        people: Vec::new(),
    })
}

/// 警方行动块：每个单位、每个阶段各自一行、各自一个时钟（§07.7）。
#[allow(dead_code)]
fn support_block(views: &[&FactView], now: f64) -> Option<DisplayBlock> {
    let facts: Vec<&FactView> = views
        .iter()
        .copied()
        .filter(|view| {
            matches!(
                view.kind,
                CardFieldKind::Support | CardFieldKind::PoliceLocation
            )
        })
        .collect();
    if facts.is_empty() {
        return None;
    }
    let mut ordered = facts;
    ordered.sort_by(|left, right| {
        support_priority(left)
            .cmp(&support_priority(right))
            .then_with(|| left.observed_at.total_cmp(&right.observed_at))
    });
    let lines = ordered
        .iter()
        .filter_map(|view| {
            try_line(
                view,
                format!("support/{}", view.fact_id()),
                &[aged_line(view, fact_text(view), tone_for(view))],
                support_priority(view),
                Some(time_of(view.observed_at, now, TimeKind::LastReport)),
            )
        })
        .collect();
    Some(DisplayBlock {
        id: "support".to_owned(),
        kind: BlockKind::Support,
        label: String::new(),
        priority: 0,
        layout: Layout::Rows,
        lines,
        people: Vec::new(),
    })
}

/// 警力行的优先级：已到场最前，请求与预计最后。
///
/// 顺序对齐上游 `PoliceChannelOverlay.qml` 的 `supportPhase` 排序：已到场 →
/// 在途/部署中 → 请求/已调派 → 仅通报 → 不可用/加油 → 撤离/返航 → 已撤离。
/// 尾部这几档上游是分开排的（「空中单位加油中」该排在「特警已到场」后面，
/// 但不该排在「已经撤了」前面），我们这里也分开。
#[allow(dead_code)]
fn support_priority(view: &FactView) -> u8 {
    match view.value("stage") {
        Some("on_scene" | "arrived" | "deployed" | "set") => 0,
        Some("en_route" | "responding" | "arriving" | "deploying") => 1,
        Some("requested" | "ordered" | "authorized" | "dispatched" | "expected") => 2,
        Some("unavailable" | "refueling" | "out_of_fuel") => 4,
        Some("returning" | "withdrawing" | "refueling_outbound") => 5,
        Some("withdrawn") => 6,
        // 「仅提到单位、没有行动阶段」和拿不准的阶段排在这里。
        _ => 3,
    }
}

/// 追踪块：信号与定位分开，没有定位就不造地点（§07.7）。
#[allow(dead_code)]
fn tracker_block(views: &[&FactView], now: f64) -> Option<DisplayBlock> {
    let facts: Vec<&FactView> = views
        .iter()
        .copied()
        .filter(|view| view.kind == CardFieldKind::Tracker)
        .collect();
    if facts.is_empty() {
        return None;
    }
    let lines = facts
        .iter()
        .filter_map(|view| {
            try_line(
                view,
                format!("tracker/{}", view.fact_id()),
                &[aged_line(view, fact_text(view), tone_for(view))],
                0,
                Some(time_of(view.observed_at, now, TimeKind::LastReport)),
            )
        })
        .collect();
    Some(DisplayBlock {
        id: "tracker".to_owned(),
        kind: BlockKind::Tracker,
        label: String::new(),
        priority: 0,
        layout: Layout::Rows,
        lines,
        people: Vec::new(),
    })
}

/// 重大事件块：警员倒地这类短命提醒（§07.6）。
#[allow(dead_code)]
fn event_block(views: &[&FactView], _now: f64) -> Option<DisplayBlock> {
    let mut facts: Vec<&FactView> = views
        .iter()
        .copied()
        .filter(|view| view.kind == CardFieldKind::Event)
        .collect();
    if facts.is_empty() {
        return None;
    }
    // 同时有多条重大事件时，警员伤亡这类确认事件排前面，同级按时间新的在前；
    // 事件块最多占两行，免得几条一般通报把卡面撑满。
    let severity = |view: &FactView| match view.value("kind").unwrap_or_default() {
        "officer_down" | "officer_killed" => 0u8,
        "officer_injured" => 1,
        _ => 2,
    };
    facts.sort_by(|left, right| {
        severity(left)
            .cmp(&severity(right))
            .then_with(|| right.observed_at.total_cmp(&left.observed_at))
    });
    facts.truncate(EVENT_MAX_LINES);
    let lines = facts
        .iter()
        .filter_map(|view| {
            try_line(
                view,
                format!("event/{}", view.fact_id()),
                &[aged_line(view, fact_text(view), event_tone(view))],
                0,
                None,
            )
        })
        .collect();
    Some(DisplayBlock {
        id: "event".to_owned(),
        kind: BlockKind::Event,
        label: String::new(),
        priority: 0,
        layout: Layout::Rows,
        lines,
        people: Vec::new(),
    })
}

/// 重大事件块最多显示几条（警员伤亡优先）。
const EVENT_MAX_LINES: usize = 2;

/// 重大事件的语气：只有警员伤亡这类确认事件才用最重的红，一般通报不抢标题。
pub(crate) fn event_tone(view: &FactView) -> Tone {
    if dimmed(view) {
        return Tone::Historical;
    }
    match view.value("kind").unwrap_or_default() {
        "officer_down" | "officer_killed" => Tone::ThreatConfirmed,
        "officer_injured" => Tone::ThreatPossible,
        _ => Tone::Reported,
    }
}

/// 只剩重大事件时，事件过期后「已归档」卡再停留多久（秒）才收起。
pub(crate) const ARCHIVE_EVENT_HOLD_SEC: f64 = 9.0;
/// 事件过期后标题下「此前 · …」小字的寿命（秒，从事件收起那一刻算起）。
pub(crate) const ARCHIVED_EVENT_NOTE_LIFE_SEC: f64 = 60.0;
/// 结束摘要（「追捕已结束」/「各单位撤回」）停留多久（秒）后收起。
pub(crate) const TERMINAL_HOLD_SEC: f64 = 10.0;

/// 事件过期后收成标题下的一行小字：「此前 · …」。
///
/// 事件块 30 秒收起后不再占一块版面，但它的内容仍值得留在标题下提醒几秒
/// 到整轮清空（或追捕结束）；颜色用历史灰蓝，和普通标题/正文区分开。
pub(crate) fn archived_event_note(text: &str) -> DisplaySpan {
    let text = format!("此前 · {text}");
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text
        .as_bytes()
        .iter()
        .chain(std::iter::once(&(Tone::Historical as u8)))
    {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    DisplaySpan {
        id: super::display_model::HEADING_ARCHIVED_EVENT_ID.to_owned(),
        fact_refs: Vec::new(),
        text,
        tone: Tone::Historical,
        freshness: lifecycle::Freshness::Historical,
        certainty: Certainty::Unknown,
        semantic_revision: hash.max(1),
        component: String::new(),
        component_revision: 0,
        last_changed_at: 0.0,
    }
}

/// 只剩事件、事件也已过期：整张卡转成「重大事件 · 已归档」，停几秒再淡出。
///
/// 以前 Event 行到 30 秒隐藏时整张卡直接消失；这张归档卡给用户一个明确的
/// 收尾（「事件还在，但已经不再更新」），而不是毫无预兆地闪没。
pub(crate) fn archived_event_card(
    text: &str,
    observed_at: f64,
    heading: &Heading,
    incident_epoch: &str,
    now: f64,
) -> DisplayCard {
    let mut card = compose(&[], heading, incident_epoch, now);
    if let Some(span) = card.heading.spans.first_mut() {
        span.id = super::display_model::HEADING_ARCHIVE_ONLY_ID.to_owned();
    }
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text
        .as_bytes()
        .iter()
        .chain(std::iter::once(&(Tone::Historical as u8)))
    {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    card.blocks.push(DisplayBlock {
        id: "event".to_owned(),
        kind: BlockKind::Event,
        label: "事件".to_owned(),
        priority: 0,
        layout: Layout::Rows,
        lines: vec![DisplayLine {
            id: "event/archived".to_owned(),
            spans: vec![DisplaySpan {
                id: "event/archived/s0".to_owned(),
                fact_refs: Vec::new(),
                text: text.to_owned(),
                tone: Tone::Historical,
                freshness: lifecycle::Freshness::Historical,
                certainty: Certainty::Unknown,
                semantic_revision: hash.max(1),
                component: String::new(),
                component_revision: 0,
                last_changed_at: observed_at,
            }],
            time: None,
            age: None,
            priority: 0,
        }],
        people: Vec::new(),
    });
    let hidden_at = observed_at
        + lifecycle::rule("majorEvent", "", &BTreeMap::new())
            .hide
            .unwrap_or(30.0);
    let until = hidden_at + ARCHIVE_EVENT_HOLD_SEC;
    card.collapse_at = Some(until);
    card.next_temporal_change_at = Some(
        card.next_temporal_change_at
            .map_or(until, |at| at.min(until)),
    );
    card
}

/// 由事实视图组装整张卡的显示模型。
#[allow(dead_code)]
pub(crate) fn compose(
    views: &[FactView],
    heading: &Heading,
    incident_epoch: &str,
    now: f64,
) -> DisplayCard {
    let by_kind = |predicate: fn(&FactView) -> bool| -> Vec<&FactView> {
        views.iter().filter(|view| predicate(view)).collect()
    };
    // 下一次卡面会变的最早音频时刻（方案 V4 §04.4）：时间桶跳动、事实老化
    // 改写、到点隐藏，都算"会变"。以前这里固定写 None，等于假装时间不会走。
    let mut change_candidates: Vec<f64> = Vec::new();
    for view in views {
        if let Some(at) = lifecycle::next_lifecycle_change(
            &view.target,
            &view.detail,
            &view.values,
            view.observed_at,
            now,
        ) {
            change_candidates.push(at);
        }
        for component in keys::component_names(&view.target, &view.values) {
            let rule =
                lifecycle::component_rule(&view.target, component, &view.detail, &view.values);
            // 组件各自从自己的时钟起算（与 component_slice / component_states
            // 同一口径）：后来只更新了颜色的载具，车型仍按旧时钟到期。
            let clock = view.component_clock(component).unwrap_or(view.observed_at);
            if let Some(at) = lifecycle::next_change_from_rule(&rule, clock, now) {
                change_candidates.push(at);
            }
        }
    }
    let mut blocks: Vec<DisplayBlock> = Vec::new();
    if let Some(block) = event_block(&by_kind(|view| view.kind == CardFieldKind::Event), now) {
        blocks.push(block);
    }
    if let Some(block) = scene_block(
        &by_kind(|view| matches!(view.kind, CardFieldKind::Location | CardFieldKind::Mobility)),
        now,
    ) {
        blocks.push(block);
    }
    if let Some(block) = threat_block(
        &by_kind(|view| view.kind == CardFieldKind::Threat && view.subject_id.is_empty()),
        now,
    ) {
        blocks.push(block);
    }
    if let Some(block) = people_block(
        &by_kind(|view| {
            matches!(
                view.kind,
                CardFieldKind::Appearance
                    | CardFieldKind::Clothing
                    | CardFieldKind::Threat
                    | CardFieldKind::Suspects
            )
        }),
        now,
    ) {
        blocks.push(block);
    }
    if let Some(block) = unassigned_block(
        &by_kind(|view| {
            matches!(
                view.kind,
                CardFieldKind::Appearance | CardFieldKind::Clothing | CardFieldKind::Threat
            )
        }),
        now,
    ) {
        blocks.push(block);
    }
    if let Some(block) = support_block(
        &by_kind(|view| {
            matches!(
                view.kind,
                CardFieldKind::Support | CardFieldKind::PoliceLocation
            )
        }),
        now,
    ) {
        blocks.push(block);
    }
    if let Some(block) = tracker_block(&by_kind(|view| view.kind == CardFieldKind::Tracker), now) {
        blocks.push(block);
    }
    // A block whose facts all produced no visible text must not leave an empty
    // label or an empty entry in the display model.
    blocks.retain(|block| {
        !block.lines.is_empty() || block.people.iter().any(|person| !person.lines.is_empty())
    });
    blocks.sort_by_key(|block| (block.kind.order(), block.priority));
    // 时间列每一行的桶跳动也算一次"会变"。
    for block in &blocks {
        for line in &block.lines {
            if let Some(time) = &line.time {
                if let Some(at) = lifecycle::next_bucket_change(time.reference_at, now) {
                    change_candidates.push(at);
                }
            }
        }
        for person in &block.people {
            for line in &person.lines {
                if let Some(time) = &line.time {
                    if let Some(at) = lifecycle::next_bucket_change(time.reference_at, now) {
                        change_candidates.push(at);
                    }
                }
            }
        }
    }
    // 标题时间显示的是 headline_at（见下方 DisplayHeading.time）；预约下一次
    // 时间桶跳动必须用同一个时刻，不能用整卡最近一次通报时间。
    if let Some(at) = heading
        .headline_at
        .and_then(|at| lifecycle::next_bucket_change(at, now))
    {
        change_candidates.push(at);
    }
    if let Some(at) = heading.next_change_at {
        change_candidates.push(at);
    }
    // 卡面右上角「更新于」显示的是整卡最近一次有效通报（`last_effective_report_at`），
    // 它自己的时间桶跳动也要预约重绘，别让年龄停在旧桶上。
    if let Some(at) = heading
        .last_report_at
        .filter(|at| *at <= now)
        .and_then(|at| lifecycle::next_bucket_change(at, now))
    {
        change_candidates.push(at);
    }
    // 标题片段没有 fact_refs：修订号取标题文字 + 语气的语义指纹，标题真正改字
    // 时才变化（C07）；同一标题在时间桶/老化里反复重建不会乱重播高亮。
    let heading_revision = {
        let mut hash: u32 = 0x811c_9dc5;
        for byte in heading
            .text
            .as_bytes()
            .iter()
            .chain(std::iter::once(&(heading.tone as u8)))
        {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash.max(1)
    };
    let heading_spans = vec![DisplaySpan {
        id: "heading/s0".to_owned(),
        fact_refs: Vec::new(),
        text: heading.text.clone(),
        tone: heading.tone,
        freshness: lifecycle::Freshness::Fresh,
        certainty: Certainty::Unknown,
        semantic_revision: heading_revision,
        component: String::new(),
        component_revision: 0,
        last_changed_at: heading
            .headline_at
            .or(heading.last_report_at)
            .unwrap_or_default(),
    }];
    DisplayCard {
        incident_epoch: incident_epoch.to_owned(),
        heading: DisplayHeading {
            spans: heading_spans,
            tone: heading.tone,
            time: heading.headline_at.map(|at| {
                time_of(
                    at,
                    now,
                    if heading.headline_at != heading.last_report_at {
                        TimeKind::LastObservation
                    } else {
                        TimeKind::LastReport
                    },
                )
            }),
        },
        blocks,
        last_effective_report_at: heading.last_report_at,
        built_at: now,
        collapse_at: None,
        fact_revision: 0,
        next_temporal_change_at: change_candidates
            .into_iter()
            .min_by(|left, right| left.total_cmp(right)),
    }
}

/// 现场块（位置 + 载具）。
#[allow(dead_code)]
fn scene_block(views: &[&FactView], now: f64) -> Option<DisplayBlock> {
    if views.is_empty() {
        return None;
    }
    Some(DisplayBlock {
        id: "scene".to_owned(),
        kind: BlockKind::Scene,
        label: String::new(),
        priority: 0,
        layout: Layout::Rows,
        lines: scene_lines_fact(views, now),
        people: Vec::new(),
    })
}

/// 未归属威胁块。
#[allow(dead_code)]
fn threat_block(views: &[&FactView], _now: f64) -> Option<DisplayBlock> {
    if views.is_empty() {
        return None;
    }
    let lines = views
        .iter()
        .filter_map(|view| {
            try_line(
                view,
                format!("threat/{}", view.fact_id()),
                &[aged_line(view, fact_text(view), tone_for(view))],
                0,
                None,
            )
        })
        .collect();
    Some(DisplayBlock {
        id: "threat".to_owned(),
        kind: BlockKind::Threat,
        label: String::new(),
        priority: 0,
        layout: Layout::Rows,
        lines,
        people: Vec::new(),
    })
}

/// 卡头：按状态优先级挑一句，并给出语气。
///
/// 方案 V3 §06.4 / D06：状态历史化与标题优先——全局失去目视且正在搜寻时写
/// 「失去目视 · 正在搜寻」；搜寻命令写「已下令搜寻」；目视事实超过 30 秒就写成
/// 「上次通报 · …」，不再说成「正在追捕」。
#[allow(dead_code)]
/// 标题判定（方案 V4 §06 / E04）。
///
/// 只用已经归并好的状态投影（`StatusContext`）和自己的生命周期，不再按类别
/// rank 猜、也不再用固定的 30 秒阈值另起一套过期规则：
///
/// 1. 全局跟丢 + 搜寻：同轮、全局、之后没有再看到人；独立的下达命令不写成
///    「正在搜寻」；
/// 2. 警方目视：重新目视优先于旧跟丢，追捕仍在就没被跟丢；
/// 3. 区域警戒：只有它确实是当前阶段时才出现，不无条件盖住新状态；
/// 4. 只有目击者/监控报告、只有疑似发现；
/// 5. 有有效情报但没有有效警情阶段：警情动态。
///
/// 任何一支都不修改事实，也不因为超时编造跟丢、搜寻或结束。
pub(crate) fn heading(
    context: &super::StatusContext,
    traits_known: bool,
    last_report_at: Option<f64>,
) -> Heading {
    let heading = |text: String, tone: Tone| Heading {
        text,
        tone,
        last_report_at,
        headline_at: last_report_at,
        next_change_at: None,
        neutral: false,
    };
    let timed = |text: String, tone: Tone, at: f64, next_change_at: Option<f64>| Heading {
        text,
        tone,
        last_report_at,
        headline_at: Some(at),
        next_change_at,
        neutral: false,
    };
    let titled = |text: String, tone: Tone, at: f64| timed(text, tone, at, None);
    let earliest = |left: Option<f64>, right: Option<f64>| match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    };
    let stale = |text: String, tone: Tone, signal: &super::PhaseSignal| {
        if signal.is_stale() {
            timed(
                with_historical_prefix(&text),
                Tone::Historical,
                signal.observed_at,
                signal.next_change_at,
            )
        } else {
            timed(text, tone, signal.observed_at, signal.next_change_at)
        }
    };

    let visual = context.visual.as_ref();
    let loss = context.loss.as_ref();
    let pursuit = context.pursuit.as_ref();
    let heat = context.heat.as_ref();

    // 当前主状态：在可靠的同作用域阶段/目视里取最新的一条。显式阶段与目视
    // 同时刻时，heat 的明示阶段优先于泛化的全局 lost，警方目视优先于旧的追捕阶段。
    #[derive(Clone, Copy)]
    enum Core<'a> {
        Heat(&'a super::PhaseSignal),
        Visual(&'a super::PhaseSignal),
        Pursuit(&'a super::PhaseSignal),
        Loss(&'a super::PhaseSignal),
    }
    fn core_key<'a>(core: Core<'a>, priority: u8) -> (f64, u8) {
        let time = match core {
            Core::Heat(signal)
            | Core::Visual(signal)
            | Core::Pursuit(signal)
            | Core::Loss(signal) => signal.observed_at,
        };
        (time, priority)
    }
    let mut winner: Option<Core<'_>> = None;
    let mut best = (f64::NEG_INFINITY, 0u8);
    let candidates = [
        heat.map(|signal| (Core::Heat(signal), 4u8)),
        visual.map(|signal| (Core::Visual(signal), 3u8)),
        pursuit.map(|signal| (Core::Pursuit(signal), 2u8)),
        loss.map(|signal| (Core::Loss(signal), 1u8)),
    ];
    for candidate in candidates.into_iter().flatten() {
        let (core, priority) = candidate;
        let key = core_key(core, priority);
        if key > best {
            best = key;
            winner = Some(core);
        }
    }
    match winner {
        Some(Core::Visual(signal)) => {
            let regained = signal.state == "regained"
                && loss.is_none_or(|loss| signal.observed_at >= loss.observed_at)
                && context
                    .search
                    .as_ref()
                    .is_none_or(|search| signal.observed_at > search.observed_at);
            if regained && !signal.is_stale() {
                return titled("重新目视".to_owned(), Tone::Visual, signal.observed_at);
            }
            // An old pursuit phase must not turn a fresh sighting back into
            // "in pursuit"; only when the sighting itself is also historical
            // does the historical pursuit wording apply.
            if pursuit.is_some_and(|pursuit| !pursuit.is_stale() || signal.is_stale()) {
                return stale("目视追捕".to_owned(), Tone::Visual, signal);
            }
            if !signal.text.trim().is_empty() {
                return stale(signal.text.clone(), Tone::Visual, signal);
            }
        }
        Some(Core::Loss(signal)) => {
            // 失去目视 + 搜寻：独立的状态标题。order/request 的命令态不等于
            // 执行态；只有 active 才写「正在搜寻」。
            if let Some(search) = context.search.as_ref() {
                if matches!(search.state.as_str(), "active" | "ordered" | "requested")
                    && !context.sighted_after_loss()
                {
                    // 组合标题只认参与它的两条信号自己的时间，不用整卡最近
                    // 一次通报时间（那可能来自无关的外貌/载具补充）。
                    let at = signal.observed_at.max(search.observed_at);
                    let next = earliest(signal.next_change_at, search.next_change_at);
                    if search.is_stale() {
                        return timed(
                            with_historical_prefix("区域搜寻"),
                            Tone::Historical,
                            at,
                            next,
                        );
                    }
                    let text = match (search.state.as_str(), signal.is_stale()) {
                        ("active", true) => "正在搜寻 · 此前失去目视",
                        ("active", false) => "失去目视 · 正在搜寻",
                        ("requested", true) => "请求搜寻 · 此前失去目视",
                        ("requested", false) => "失去目视 · 请求搜寻",
                        (_, true) => "已下令搜寻 · 此前失去目视",
                        (_, false) => "失去目视 · 已下令搜寻",
                    };
                    return timed(text.to_owned(), Tone::Search, at, next);
                }
            }
            return stale("失去目视".to_owned(), Tone::Search, signal);
        }
        Some(Core::Pursuit(signal)) => {
            if !signal.text.trim().is_empty() {
                return stale(signal.text.clone(), Tone::Visual, signal);
            }
        }
        Some(Core::Heat(signal)) => {
            // V6 G10：本卡确实呈现有效人物/载具特征时，标题只写「区域警戒」；
            // 没有任何可显示特征时保留「目标特征未知」提示。
            let text = if traits_known {
                "区域警戒".to_owned()
            } else {
                "区域警戒 · 目标特征未知".to_owned()
            };
            return stale(text, Tone::Search, signal);
        }
        None => {}
    }

    // 只有单位/车辆范围的跟丢：单列提示，不冒称全局失去目视。
    if let Some(scoped) = context.scoped_loss.as_ref() {
        let newer_than_report = [
            context.witness_report.as_ref(),
            context.reported_sighting.as_ref(),
            context.suspected.as_ref(),
        ]
        .into_iter()
        .flatten()
        .all(|other| scoped.observed_at >= other.observed_at);
        if newer_than_report {
            return stale(scoped.text.clone(), Tone::Search, scoped);
        }
    }
    // 只有目击者/监控的报告，或来源不明的通报、疑似发现。
    if let Some(witness) = context.witness_report.as_ref() {
        let text = match witness.source {
            super::ReportSource::Monitor => "收到监控通报",
            _ => "收到目击报告",
        };
        return stale(text.to_owned(), Tone::Reported, witness);
    }
    if let Some(reported) = context.reported_sighting.as_ref() {
        return stale("通报发现目标".to_owned(), Tone::Reported, reported);
    }
    if let Some(suspected) = context.suspected.as_ref() {
        return stale("疑似发现目标".to_owned(), Tone::Uncertain, suspected);
    }
    let mut neutral = heading("警情动态".to_owned(), Tone::Primary);
    neutral.neutral = true;
    neutral
}

#[cfg(test)]
mod tests {
    use super::super::fact_view::{Certainty, CertaintyProfile, FactView};
    use super::super::lifecycle::Freshness;
    use super::super::{PhaseSignal, ReportSource, StatusContext};
    use super::{compose, heading, support_priority, with_historical_prefix, Heading};
    use crate::police_status::display_model::Tone;
    use crate::police_status::CardFieldKind;

    fn fact_view(
        target: &str,
        kind: CardFieldKind,
        values: &[(&str, &str)],
        observed_at: f64,
        clocks: &[(&str, f64)],
    ) -> FactView {
        FactView {
            target: target.to_owned(),
            detail: String::new(),
            subject_id: "first".to_owned(),
            subject: None,
            slot: String::new(),
            kind,
            values: values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            text: String::new(),
            observed_at,
            last_reported_at: observed_at,
            last_changed_at: observed_at,
            revision: 1,
            report_source: "air-test".to_owned(),
            freshness: Freshness::Fresh,
            certainty_profile: CertaintyProfile {
                evidence: Certainty::Confirmed,
                evidence_raw: "confirmed".to_owned(),
                domain: Certainty::Unknown,
                domain_raw: String::new(),
                time_scope: String::new(),
                source: "police".to_owned(),
            },
            evidence_source: "police".to_owned(),
            time_scope: String::new(),
            action_phase: String::new(),
            reported: false,
            age_seconds: Some(0),
            components: clocks
                .iter()
                .map(|(name, _)| ((*name).to_owned(), Freshness::Fresh))
                .collect(),
            component_revisions: Vec::new(),
            component_clocks: clocks
                .iter()
                .map(|(name, clock)| ((*name).to_owned(), *clock))
                .collect(),
        }
    }

    fn heading_text(text: &str, headline_at: Option<f64>, last_report_at: Option<f64>) -> Heading {
        Heading {
            text: text.to_owned(),
            tone: Tone::Primary,
            last_report_at,
            headline_at,
            next_change_at: None,
            neutral: false,
        }
    }

    /// 上游把警力阶段排成：已到场 → 在途 → 请求 → 仅通报 → 不可用/加油 →
    /// 撤离/返航 → 已撤离。尾部这几档分开排，「加油中」就不该排在「已撤离」
    /// 前面。
    #[test]
    fn the_support_order_follows_the_upstream_stage_ranking() {
        let priority = |stage: &str| {
            support_priority(&fact_view(
                "deployment",
                CardFieldKind::Support,
                &[("unit", "特警"), ("stage", stage)],
                100.0,
                &[],
            ))
        };
        assert_eq!(priority("on_scene"), 0);
        assert_eq!(priority("en_route"), 1);
        assert_eq!(priority("requested"), 2);
        assert_eq!(priority("reported"), 3);
        assert_eq!(priority("unavailable"), 4);
        assert_eq!(priority("refueling"), 4);
        assert_eq!(priority("returning"), 5);
        assert_eq!(priority("withdrawn"), 6);
    }

    #[test]
    fn historical_prefix_is_applied_at_most_once() {
        assert_eq!(with_historical_prefix("区域警戒"), "上次通报：区域警戒");
        assert_eq!(
            with_historical_prefix("上次通报：区域警戒"),
            "上次通报：区域警戒"
        );
        assert_eq!(
            with_historical_prefix("最后已知载具：跑车"),
            "最后已知载具：跑车"
        );
        assert_eq!(with_historical_prefix("最后通报向北"), "最后通报向北");
        assert_eq!(
            with_historical_prefix("警力部署点：贝尔岬"),
            "上次通报：警力部署点（贝尔岬）"
        );
    }

    /// C04：组件按自己的时钟预约下一次变化，不拿整条事实的 observed_at 顶替。
    #[test]
    fn a_component_is_scheduled_by_its_own_clock_not_the_fact_clock() {
        let view = fact_view(
            "mobility",
            CardFieldKind::Mobility,
            &[
                ("mode", "car"),
                ("model", "经典跑车"),
                ("colorLabel", "红色"),
            ],
            100.0,
            &[("mode", 100.0), ("model", 100.0), ("color", 120.0)],
        );
        // 卡头没有最近通报时间，避免「更新于」的时间桶重绘盖过组件时钟。
        let card = compose(
            &[view],
            &heading_text("警情动态", None, None),
            "incident-test",
            131.0,
        );
        // 车型/方式在 100 秒起算，130 秒已经走过新鲜边界（下一次 160 秒）；
        // 颜色自己在 120 秒才更新，新鲜边界在 150 秒——旧算法用整条事实的
        // 100 秒给颜色起算，会把 150 秒这次变化漏成 160 秒。
        assert_eq!(card.next_temporal_change_at, Some(150.0));
    }

    /// C04：标题时间桶跟 headline_at 走，不跟整卡最近一次通报走。
    #[test]
    fn the_heading_time_bucket_follows_headline_at() {
        let card = compose(
            &[],
            &heading_text("目视追捕", Some(100.0), Some(150.0)),
            "incident-test",
            125.0,
        );
        // 标题显示 100 秒的「25秒前」，下一档 30 秒在 130；后来的 150 秒
        // 通报与标题无关。
        assert_eq!(card.next_temporal_change_at, Some(130.0));
    }

    /// 同时有多条重大事件：警员伤亡优先、最新的在前，最多显示两条。
    #[test]
    fn multiple_events_are_ordered_by_severity_and_capped() {
        let mut radio = fact_view(
            "majorEvent",
            CardFieldKind::Event,
            &[("kind", "radio_report")],
            100.0,
            &[],
        );
        radio.text = "有人持械".to_owned();
        let mut down = fact_view(
            "majorEvent",
            CardFieldKind::Event,
            &[("kind", "officer_down")],
            101.0,
            &[],
        );
        down.text = "警员倒地".to_owned();
        let mut injured = fact_view(
            "majorEvent",
            CardFieldKind::Event,
            &[("kind", "officer_injured")],
            102.0,
            &[],
        );
        injured.text = "警员受伤".to_owned();
        let card = compose(
            &[radio, down, injured],
            &heading_text("重大事件", Some(101.0), Some(102.0)),
            "incident-test",
            105.0,
        );
        let block = card
            .blocks
            .iter()
            .find(|block| block.kind == crate::police_status::display_model::BlockKind::Event)
            .expect("event block");
        let texts: Vec<String> = block
            .lines
            .iter()
            .map(|line| line.spans.iter().map(|span| span.text.as_str()).collect())
            .collect();
        assert_eq!(texts, vec!["警员倒地", "警员受伤"]);
    }

    /// 卡面「更新于」按整卡最近一次有效通报走：它的时间桶也要预约重绘。
    #[test]
    fn the_last_report_age_bucket_is_a_temporal_change_candidate() {
        let card = compose(
            &[],
            &heading_text("目视追捕", Some(100.0), Some(150.0)),
            "incident-test",
            150.0,
        );
        // 标题自己的桶在 160 秒（50 秒 → 60 秒）；「更新于」按 150 秒的最近
        // 通报算，5 秒一档，下一档在 155 秒，要更早。
        assert_eq!(card.next_temporal_change_at, Some(155.0));
    }

    /// C04：标题自己的新鲜/历史边界也进入下一次变化的候选。
    #[test]
    fn the_heading_state_change_is_a_temporal_change_candidate() {
        let mut heading = heading_text("目视追捕", Some(100.0), Some(100.0));
        heading.next_change_at = Some(107.0);
        let card = compose(&[], &heading, "incident-test", 105.0);
        assert_eq!(card.next_temporal_change_at, Some(107.0));
    }

    /// C05：历史化的搜索标题使用参与它的信号时间，不用无关的最近通报时间。
    #[test]
    fn a_stale_search_heading_keeps_the_search_time_not_the_latest_report() {
        let mut context = StatusContext::default();
        context.loss = Some(PhaseSignal {
            state: "visual_lost".to_owned(),
            text: "失去目视".to_owned(),
            observed_at: 100.0,
            freshness: Freshness::Stale,
            source: ReportSource::Police,
            next_change_at: None,
        });
        context.search = Some(PhaseSignal {
            state: "active".to_owned(),
            text: "搜寻中".to_owned(),
            observed_at: 120.0,
            freshness: Freshness::Stale,
            source: ReportSource::Police,
            next_change_at: None,
        });
        let heading = heading(&context, false, Some(170.0));
        assert_eq!(heading.text, "上次通报：区域搜寻");
        assert_eq!(heading.tone, Tone::Historical);
        assert_eq!(heading.headline_at, Some(120.0));
        assert_eq!(
            heading.last_report_at,
            Some(170.0),
            "整卡最近通报时间仍用于诊断，但不冒充标题时间"
        );
    }
}
