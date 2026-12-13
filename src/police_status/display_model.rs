//! 方案 V2 §7：纯显示层契约。
//!
//! 这里只回答「卡上出现了哪些块、行、片段」，不持有任何事实真相：内容一律来自
//! `Intelligence::card()` 已经算好的 `Card`，本模块不做语义判断，也不反向解析文字。
//! 片段 ID 由「块 + 主体 + 槽位」构成，因此只随时间桶变化时保持稳定——渲染端可以
//! 用它做局部淡出/高亮，而不会因为年龄从 19 秒跳到 20 秒整行重新闪一次。

use super::{Card, CardSection};

/// 一个可单独上色的文字片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySpan {
    pub id: String,
    pub text: String,
    pub alert: bool,
    pub muted: bool,
}

/// 一行显示内容；`time` 为右侧时间列的秒数（只有部分块显示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayLine {
    pub id: String,
    pub text: String,
    pub spans: Vec<DisplaySpan>,
    pub time: Option<u32>,
}

/// 一个显示块（现场 / 人物 / 警方行动 …）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayBlock {
    pub label: String,
    pub shows_time: bool,
    pub lines: Vec<DisplayLine>,
}

/// 整张卡的显示模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCard {
    pub title: String,
    pub title_age: Option<u32>,
    pub blocks: Vec<DisplayBlock>,
}

fn line_id(block: usize, slot: usize) -> String {
    format!("b{block}/l{slot}")
}

fn span_id(block: usize, slot: usize, index: usize) -> String {
    format!("b{block}/l{slot}/s{index}")
}

impl CardSection<'_> {
    /// 把一段事实行转成显示行：片段沿用组合器给出的分区（颜色），
    /// 只有整行文字时才补一个覆盖全行的片段，保证渲染端永远有片段可上色。
    fn display_lines(&self, block: usize, first_slot: usize) -> Vec<DisplayLine> {
        self.lines
            .iter()
            .enumerate()
            .map(|(offset, line)| {
                let slot = first_slot + offset;
                let spans = if line.spans.is_empty() {
                    vec![DisplaySpan {
                        id: span_id(block, slot, 0),
                        text: line.text.clone(),
                        alert: false,
                        muted: false,
                    }]
                } else {
                    line.spans
                        .iter()
                        .enumerate()
                        .map(|(index, span)| DisplaySpan {
                            id: span_id(block, slot, index),
                            text: span.text.clone(),
                            alert: span.alert,
                            muted: span.muted,
                        })
                        .collect()
                };
                DisplayLine {
                    id: line_id(block, slot),
                    text: line.text.clone(),
                    spans,
                    time: line.age,
                }
            })
            .collect()
    }
}

/// 由 `Card` 生成显示模型；内容与顺序完全跟随 `Card::sections()`。
pub(crate) fn build(card: &Card) -> DisplayCard {
    let blocks = card
        .sections()
        .into_iter()
        .enumerate()
        .map(|(index, section)| DisplayBlock {
            label: section.label.to_owned(),
            shows_time: section.shows_time,
            lines: section.display_lines(index, 0),
        })
        .collect();
    DisplayCard {
        title: card.heading.clone(),
        title_age: card.heading_age,
        blocks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::police_status::{CardField, CardFieldKind};

    fn card(age: Option<u32>) -> Card {
        Card::new("目视追捕", Some(age.unwrap_or(0))).with_fields(vec![
            CardField {
                stale: false,
                slot: String::new(),
                kind: CardFieldKind::Mobility,
                value: "蓝色轿车".into(),
                age,
                subject: None,
                observed_at_us: 10_000_000,
                reported: false,
                muted: false,
            },
            CardField {
                stale: false,
                slot: String::new(),
                kind: CardFieldKind::Location,
                value: "最后已知位置：旧码头".into(),
                age,
                subject: None,
                observed_at_us: 10_000_000,
                reported: false,
                muted: false,
            },
        ])
    }

    /// 只换时间桶（19 秒 → 20 秒）不能让片段 ID 变，否则整行会重新闪一次。
    #[test]
    fn span_ids_ignore_the_time_bucket() {
        let early = build(&card(Some(19)));
        let late = build(&card(Some(20)));
        let ids = |model: &DisplayCard| {
            model
                .blocks
                .iter()
                .flat_map(|block| block.lines.iter())
                .flat_map(|line| line.spans.iter())
                .map(|span| span.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&early), ids(&late));
        assert_eq!(early.title_age, Some(19));
        assert_eq!(late.title_age, Some(20));
    }

    /// 片段拼回来必须等于整行文字，颜色分区不能漏字。
    #[test]
    fn spans_always_cover_the_whole_line() {
        let model = build(&card(Some(3)));
        for block in &model.blocks {
            for line in &block.lines {
                let joined = line
                    .spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>();
                assert_eq!(joined, line.text);
                assert!(!line.spans.is_empty());
            }
        }
        assert_eq!(model.title, "目视追捕");
    }
}
