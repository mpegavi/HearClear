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

use super::{Card, CardField, CardFieldKind, CardLine, CardSection, CardSectionKind, CardSpan};

/// 不同阶段词说明这是「移动方式」而不是「车辆名词」，遇到就不要和颜色直接粘。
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
const CLOTHING_PARTS: [&str; 4] = ["上装", "下装", "头饰", "连身装"];

pub(crate) fn sections(card: &Card) -> Vec<CardSection<'_>> {
    use CardFieldKind::*;
    use CardSectionKind::{Deployments, Scene, Subject, Suspects, Unassigned};

    let mut groups = BTreeMap::<CardSectionKind, Vec<&CardField>>::new();
    for field in &card.fields {
        let group = match (field.kind, field.subject.as_ref()) {
            (Appearance | Clothing | Threat, Some(subject)) => Subject(subject),
            (Appearance | Clothing | Threat, None) => Unassigned,
            (Location | Mobility | Tracker | Event, _) => Scene,
            (PoliceLocation | Support, _) => Deployments,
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
            let lines = match group {
                Scene => scene_lines(&fields),
                Deployments => deployment_lines(&fields),
                Suspects => fields
                    .iter()
                    .map(|field| plain_line(&field.value, field.age))
                    .collect(),
                Subject(subject) => subject_lines(subject, &fields, subject_count > 1),
                Unassigned => fields
                    .iter()
                    .map(|field| plain_line(&phrase_for(field.kind, &field.value), field.age))
                    .collect(),
            };
            // 标题区（`Phase`/`Visual`/`Search`）由 `Card.heading` 单独画，这里不再重复。
            CardSection {
                label: "",
                lines,
                chips: false,
            }
        })
        .filter(|section| !section.lines.is_empty())
        .collect()
}

fn plain_line(text: &str, age: Option<u32>) -> CardLine {
    CardLine {
        text: text.to_owned(),
        age,
        spans: Vec::new(),
    }
}

fn phrase_for(kind: CardFieldKind, value: &str) -> String {
    match kind {
        CardFieldKind::Clothing => clothing_phrase(value),
        CardFieldKind::Appearance => appearance_phrase(value),
        _ => value.to_owned(),
    }
}

/// 场景区：位置与载具。多条位置播报只保留最新的一条（旧的「疑似地点」不会和
/// 新的「最后目击」并列），载具若有就并进同一行，颜色词单独成段供渲染端标红。
fn scene_lines(fields: &[&CardField]) -> Vec<CardLine> {
    let mut mobility: Option<&CardField> = None;
    let mut place: Option<&CardField> = None;
    let mut extras: Vec<CardLine> = Vec::new();
    for field in fields {
        match field.kind {
            CardFieldKind::Mobility if mobility.is_none() => mobility = Some(field),
            CardFieldKind::Mobility => {}
            CardFieldKind::Location => {
                if place.is_none_or(|current| field.observed_at_us >= current.observed_at_us) {
                    place = Some(field);
                }
            }
            CardFieldKind::Tracker => {
                extras.push(plain_line(&format!("定位 · {}", field.value), field.age))
            }
            _ => extras.push(plain_line(&field.value, field.age)),
        }
    }

    let mut lines = Vec::new();
    let vehicle = mobility
        .filter(|field| !field.value.trim().is_empty())
        .map(|field| {
            (
                field,
                vehicle_text(&field.value),
                vehicle_spans(&field.value),
            )
        });

    match (place, vehicle) {
        (Some(place), Some((mob, text, spans))) => {
            // 位置 + 载具合成一句；颜色段在载具内偏移一位。
            let mut line_spans = vec![CardSpan::plain(format!("{} · ", place.value))];
            line_spans.extend(spans);
            lines.push(CardLine {
                text: format!("{} · {text}", place.value),
                age: mob.age.or(place.age),
                spans: line_spans,
            });
        }
        (Some(place), None) => lines.push(plain_line(&place.value, place.age)),
        (None, Some((mob, text, spans))) => lines.push(CardLine {
            text,
            age: mob.age,
            spans,
        }),
        (None, None) => {}
    }
    lines.extend(extras);
    lines
}

/// 载具显示文字：颜色与型号直接粘成「蓝色轿车」，带移动方式词时保留原样。
fn vehicle_text(value: &str) -> String {
    let tokens = split_tokens(value);
    if tokens.len() <= 1 || tokens.iter().any(|token| MODE_WORDS.contains(token)) {
        return value.trim().to_owned();
    }
    tokens.concat()
}

/// 载具分段：第一段（颜色）用强调色，其余平色；分段拼起来必须等于显示文字。
fn vehicle_spans(value: &str) -> Vec<CardSpan> {
    let tokens = split_tokens(value);
    if tokens.len() <= 1 || tokens.iter().any(|token| MODE_WORDS.contains(token)) {
        return Vec::new();
    }
    let mut spans = vec![CardSpan {
        text: tokens[0].to_owned(),
        alert: true,
    }];
    let rest = tokens[1..].concat();
    if !rest.is_empty() {
        spans.push(CardSpan::plain(rest));
    }
    spans
}

/// 警方行动区：同一时刻通报的部署点连成一行，支援单位并成一句「空中一号在途、特警已到场」。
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
    if !support.is_empty() {
        let age = support.iter().filter_map(|(age, _)| *age).min();
        let text = support
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("、");
        lines.push(CardLine {
            text,
            age,
            spans: Vec::new(),
        });
    }
    lines
}

/// 单个嫌疑人的情报：外貌一行、衣着一行、威胁一行，前面可选一行姓名。
fn subject_lines(
    subject: &super::CardSubject,
    fields: &[&CardField],
    show_header: bool,
) -> Vec<CardLine> {
    let mut lines = Vec::new();
    if show_header {
        lines.push(plain_line(&subject.label, None));
    }
    let mut clothing: Vec<String> = Vec::new();
    let mut clothing_age: Option<u32> = None;
    for field in fields {
        match field.kind {
            CardFieldKind::Appearance => {
                let text = appearance_phrase(&field.value);
                if !text.is_empty() {
                    lines.push(plain_line(&text, field.age));
                }
            }
            CardFieldKind::Clothing => {
                let text = clothing_phrase(&field.value);
                if !text.is_empty() {
                    clothing.push(text);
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
                    lines.push(plain_line(text, field.age));
                }
            }
            _ => {}
        }
    }
    if !clothing.is_empty() {
        lines.push(CardLine {
            text: clothing.join("、"),
            age: clothing_age,
            spans: Vec::new(),
        });
    }
    lines
}

/// 衣着：丢掉「上装/下装/头饰/连身装」这种段名，颜色与类型直接粘成「黑色夹克」。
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

/// 外貌：按逗号串起短句，避免「男性 · 高个子 · 短发」这种机械分隔。
fn appearance_phrase(value: &str) -> String {
    let tokens = split_tokens(value);
    if tokens.len() <= 1 {
        return value.trim().to_owned();
    }
    tokens.join("，")
}

/// 支援单位：去掉「 · 」分隔，「空中一号 · 返航中」读成「空中一号返航中」。
fn support_phrase(value: &str) -> String {
    value.split(" · ").collect::<Vec<_>>().join("")
}

fn split_tokens(value: &str) -> Vec<&str> {
    value
        .split(" · ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect()
}
