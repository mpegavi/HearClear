//! 上游 Veyra 状态卡的完整移植：快照、显示状态机、排版与矢量绘制指令。
#![allow(dead_code)]

mod derived;
mod engine;
mod model;
mod scene;

#[allow(unused_imports)]
pub(crate) use engine::{Engine, Frame, Input};
pub(crate) use model::{UpstreamStatus, WantedStyle};
#[allow(unused_imports)]
pub(crate) use scene::{
    Align, Color, Element, Metrics, Painter, Rect, Stroke, TextRun, VAlign, Weight,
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

pub(super) fn next_wanted_style(
    fields: &BTreeMap<FieldKey, KnownField>,
    previous: Option<&WantedStyle>,
    stamp: f64,
) -> Option<WantedStyle> {
    model::next_wanted_style(fields, previous, stamp)
}
