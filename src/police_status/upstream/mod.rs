//! 上游 Veyra 状态卡的完整移植：快照、显示状态机、排版与矢量绘制指令。
#![allow(dead_code)]

mod derived;
mod engine;
mod model;
mod scene;

#[allow(unused_imports)]
pub(crate) use engine::{Engine, Frame, Input};
pub(crate) use model::UpstreamStatus;
#[allow(unused_imports)]
pub(crate) use scene::{
    Align, Color, Element, Metrics, Painter, Rect, Stroke, TextRun, VAlign, Weight,
};

use super::{FieldKey, KnownField};
use std::collections::BTreeMap;

pub(super) fn build(fields: &BTreeMap<FieldKey, KnownField>) -> UpstreamStatus {
    model::build(fields)
}
