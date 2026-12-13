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

fn plain_line(text: &str, age: Option<u32>) -> CardLine {
    CardLine {
        key: String::new(),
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

/// 场景区：位置与载具。
///
/// 方案 V2 §6.4 / D09：位置按「角色槽位」各自保留最新一条——最后目击地点不会
/// 覆盖警方的搜寻范围，方向也不会挤掉地点；载具只和一条地点行合并成
/// 「驾驶黑色轿车」，其余角色各占一行。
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
        muted: false,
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
fn support_phrase(value: &str) -> String {
    value.split(" · ").collect::<Vec<_>>().join("")
}

/// 把若干片段拼成一行：文字用分隔符连接，同时给出逐段 span，
/// 让渲染端能给「未确认」的片段单独上色（需求 §7.6）。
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

fn split_tokens(value: &str) -> Vec<&str> {
    value
        .split(" · ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect()
}
