//! 上游 Veyra 状态卡的完整移植：快照、显示状态机、排版与矢量绘制指令。
#![allow(dead_code)]

mod caption;
mod derived;
mod engine;
mod icons;
mod model;
mod scene;

#[allow(unused_imports)]
pub(crate) use caption::{
    has_cjk, item_from_caption, items_from_feed, items_from_feed_with, CaptionEngine, CaptionFrame,
    CaptionItem,
};
#[allow(unused_imports)]
pub(crate) use engine::{shift_elements_y, Engine, Frame, Input};
#[allow(unused_imports)]
pub(crate) use icons::icon_rgba;
#[allow(unused_imports)]
pub(crate) use model::{is_visible_support_unit, UpstreamStatus, WantedStyle};
#[allow(unused_imports)]
pub(crate) use scene::{
    Align, Color, Element, InkKind, Metrics, Painter, Px, Rect, ShadowTap, Stroke, TextRun,
    UpstreamLook, VAlign, Weight,
};

use super::{FieldKey, KnownField};
use std::collections::BTreeMap;

pub(super) fn build_with(
    fields: &BTreeMap<FieldKey, KnownField>,
    intelligence_update: Option<f64>,
    previous_wanted_style: Option<&WantedStyle>,
) -> UpstreamStatus {
    model::build_with(fields, intelligence_update, previous_wanted_style)
}

/// 同 `build_with`，但可以指定「样式状态变了时用哪个时刻」（过期重算用）。
pub(super) fn build_with_stamp(
    fields: &BTreeMap<FieldKey, KnownField>,
    intelligence_update: Option<f64>,
    previous_wanted_style: Option<&WantedStyle>,
    stamp: Option<f64>,
) -> UpstreamStatus {
    model::build_with_stamp(fields, intelligence_update, previous_wanted_style, stamp)
}

/// 设置页「位置预览」里的动态状态卡样例，取一套覆盖主要区块的代表性状态：
/// 追捕标题与徽标、移动与位置、嫌疑人外貌与衣着、持械标签、支援单位芯片。
pub(crate) fn preview_status() -> UpstreamStatus {
    use model::{
        Action, ClothingPerson, Deployment, Garment, Location, Mobility, Person, Threat,
        UpstreamStatus, Vision, WantedStyle,
    };
    let mut parts = BTreeMap::new();
    for (part, kind, color, color_label) in [
        ("headgear", "黑色棒球帽", "black", "黑色"),
        ("top", "深色连帽衫", "black", "黑色"),
        ("bottom", "蓝色牛仔裤", "blue", "蓝色"),
    ] {
        parts.insert(
            part.to_owned(),
            Garment {
                part: part.to_owned(),
                kind: kind.to_owned(),
                type_key: kind.to_owned(),
                color_key: color.to_owned(),
                color_label: color_label.to_owned(),
                description: kind.to_owned(),
                updated_at: 1.0,
                type_updated_at: Some(1.0),
                color_updated_at: Some(1.0),
            },
        );
    }
    UpstreamStatus {
        visual: Some(Vision {
            state: "reported".to_owned(),
            detail: String::new(),
            updated_at: 1.0,
            time_scope: "current".to_owned(),
        }),
        action: Some(Action {
            state: "pursuit".to_owned(),
            label: "目视追捕".to_owned(),
            updated_at: 1.0,
        }),
        wanted_style: Some(WantedStyle {
            state: "pursuit".to_owned(),
            updated_at: 1.0,
        }),
        threat: Some(Threat {
            label: "确认持械".to_owned(),
            certainty: "confirmed".to_owned(),
            updated_at: 1.0,
        }),
        mobility: Some(Mobility {
            mode: "car".to_owned(),
            reported_mode: "car".to_owned(),
            model: "绝致刺刑官".to_owned(),
            vehicle_class: "跑车".to_owned(),
            description: "深蓝色绝致刺刑官".to_owned(),
            color_key: "blue".to_owned(),
            color_label: "深蓝色".to_owned(),
            updated_at: 1.0,
            possible: false,
            modifier: String::new(),
            era: String::new(),
            movement_detail: String::new(),
            mode_updated_at: Some(1.0),
            model_updated_at: Some(1.0),
            vehicle_class_updated_at: Some(1.0),
            color_key_updated_at: Some(1.0),
            modifier_updated_at: None,
            era_updated_at: None,
            movement_detail_updated_at: None,
        }),
        location: Some(Location {
            place: "西风群岛旧码头".to_owned(),
            direction: String::new(),
            heading: "向北".to_owned(),
            role: "reported".to_owned(),
            source: "officer".to_owned(),
            time_scope: "current".to_owned(),
            updated_at: 1.0,
            kind: "known".to_owned(),
        }),
        people: vec![Person {
            subject_id: "suspect_a".to_owned(),
            name: "杰森·杜瓦尔".to_owned(),
            identity_confirmed: true,
            description: "短发 · 戴墨镜".to_owned(),
            marking: String::new(),
            marking_updated_at: None,
            base_description_updated_at: Some(1.0),
            identity_updated_at: Some(1.0),
            known: true,
            dye_marked: false,
            updated_at: 1.0,
            report_id: String::new(),
        }],
        clothing: vec![ClothingPerson {
            subject_id: "suspect_a".to_owned(),
            report_id: String::new(),
            parts,
        }],
        deployments: vec![
            // 更新时间放到两秒前（相对 audio_now=1.0），预览直接落到看板芯片，
            // 不播通报横幅，避免把样例卡挤出预览框。
            Deployment {
                unit: "空中单位".to_owned(),
                stage: "en_route".to_owned(),
                label: String::new(),
                direction: String::new(),
                action: String::new(),
                additional: false,
                notice_only: false,
                asset_id: String::new(),
                updated_at: -1.0,
            },
            Deployment {
                unit: "特警".to_owned(),
                stage: "on_scene".to_owned(),
                label: String::new(),
                direction: String::new(),
                action: String::new(),
                additional: false,
                notice_only: false,
                asset_id: String::new(),
                updated_at: -1.0,
            },
            Deployment {
                unit: "路障".to_owned(),
                stage: "requested".to_owned(),
                label: String::new(),
                direction: String::new(),
                action: String::new(),
                additional: false,
                notice_only: false,
                asset_id: String::new(),
                updated_at: -1.0,
            },
        ],
        ..UpstreamStatus::default()
    }
}

pub(super) fn next_wanted_style(
    fields: &BTreeMap<FieldKey, KnownField>,
    previous: Option<&WantedStyle>,
    stamp: f64,
) -> Option<WantedStyle> {
    model::next_wanted_style(fields, previous, stamp)
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    struct FixedMetrics;

    impl Metrics for FixedMetrics {
        fn advance(&self, text: &str, size: f32, _weight: Weight) -> f32 {
            text.chars()
                .map(|ch| if ch.is_ascii() { size * 0.55 } else { size })
                .sum()
        }

        fn line_height(&self, size: f32, _weight: Weight) -> f32 {
            (size * 1.448).max(1.0)
        }
    }

    #[test]
    fn preview_status_renders_a_visible_card_with_sample_facts() {
        let status = preview_status();
        let mut engine = Engine::default();
        let frame = engine.update(
            Input {
                wall: 1.0,
                audio_now: 1.0,
                reduced_motion: true,
                caption_visible: false,
                has_video_area: true,
                width_limit: 0.0,
            },
            Some(&status),
            &[],
            &FixedMetrics,
        );
        assert!(frame.visible);
        assert!(frame.bounds.w > 0.0 && frame.bounds.h > 0.0);
        let texts: Vec<String> = frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::Text(run) => Some(run.text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|text| text.contains("西风群岛旧码头")),
            "{texts:?}"
        );
    }
}
