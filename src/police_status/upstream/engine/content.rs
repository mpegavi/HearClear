//! 状态卡内部排版与元素生成（执行 `build_status_content`），按上游 2.2.5.9
//! `PoliceChannelOverlay.qml` 的 CardText / CardTicker / ClueIcon 几何实现。

use super::*;
use crate::police_status::upstream::scene::{InkKind, Px};

/// 卡片文字的上游 `cardTextScale` 有效字号：文字整体按比例微缩，但布局测量
/// 仍以 QML 的 `FontMetrics.advanceWidth`（原始像素字号）为准。
pub(super) fn card_font_size(px: f32) -> f32 {
    px * card_text_scale(px)
}

pub(super) fn ticker_height(metrics: &dyn Metrics, px: f32, weight: Weight) -> f32 {
    (metrics.line_height(px, weight) * card_text_scale(px))
        .ceil()
        .max(1.0)
}

pub(super) fn raw_line_height(metrics: &dyn Metrics, px: f32, weight: Weight) -> f32 {
    metrics.line_height(px, weight).ceil().max(1.0)
}

pub(super) fn clothing_band_height(metrics: &dyn Metrics) -> f32 {
    (metrics.line_height(metrics.px(Px::Body), Weight::Medium) + 2.0)
        .ceil()
        .max(1.0)
}

pub(super) fn person_line_height(metrics: &dyn Metrics) -> f32 {
    CLUE_ICON_SIZE.max(ticker_height(metrics, metrics.px(Px::Body), Weight::Medium))
}

fn person_title_visible(
    person: &AppearanceColumn,
    slot: usize,
    columns: &[AppearanceColumn],
) -> bool {
    person_title_shown(&person.person, slot, columns)
}

pub(super) fn person_block_height(
    column: &AppearanceColumn,
    slot: usize,
    columns: &[AppearanceColumn],
    metrics: &dyn Metrics,
) -> f32 {
    let title_h = if person_title_visible(column, slot, columns) {
        raw_line_height(metrics, metrics.px(Px::Heading), Weight::DemiBold)
    } else {
        0.0
    };
    let line_h = if !appearance_text(&column.person).is_empty() {
        person_line_height(metrics)
    } else {
        0.0
    };
    let rows_h = if column.rows.is_empty() {
        0.0
    } else {
        column.rows.len() as f32 * (clothing_band_height(metrics) + 2.0) - 2.0
    };
    let parts: Vec<f32> = [title_h, line_h, rows_h]
        .into_iter()
        .filter(|value| *value > 0.0)
        .collect();
    parts.iter().sum::<f32>() + 2.0 * (parts.len().saturating_sub(1) as f32)
}

pub(super) fn person_offset(
    slot: usize,
    columns: &[AppearanceColumn],
    people_columns: usize,
    metrics: &dyn Metrics,
) -> f32 {
    let people_columns = people_columns.max(1);
    let rows = slot / people_columns;
    let mut y = 0.0_f32;
    for row in 0..rows {
        let mut height = 0.0_f32;
        let start = row * people_columns;
        let end = ((row + 1) * people_columns).min(columns.len());
        for index in start..end {
            height = height.max(person_block_height(
                &columns[index],
                index,
                columns,
                metrics,
            ));
        }
        if height > 0.0 {
            y += height + 8.0;
        }
    }
    y
}

pub(super) fn people_grid_height(
    columns: &[AppearanceColumn],
    people_columns: usize,
    metrics: &dyn Metrics,
) -> f32 {
    if columns.is_empty() {
        return 0.0;
    }
    let people_columns = people_columns.max(1);
    let slots = columns.len().div_ceil(people_columns) * people_columns;
    (person_offset(slots, columns, people_columns, metrics) - 8.0).max(0.0)
}

fn appearance_header_height(data: &CardData<'_>, metrics: &dyn Metrics) -> f32 {
    let mut height = CLUE_ICON_SIZE.max(raw_line_height(
        metrics,
        metrics.px(Px::Heading),
        Weight::DemiBold,
    ));
    if data.threat.is_some() || data.identity_header {
        height = height.max(18.0);
    }
    let _ = metrics;
    height
}

fn appearance_height(data: &CardData<'_>, metrics: &dyn Metrics) -> f32 {
    appearance_header_height(data, metrics) + 4.0 + data.people_grid_height
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SupportSlot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

pub(super) fn support_chip_width(item: &Deployment, metrics: &dyn Metrics) -> f32 {
    metrics
        .advance(&stage_label(item), metrics.px(Px::Support), Weight::Medium)
        .ceil()
        + 31.0
}

pub(super) fn support_slots(
    items: &[Deployment],
    row_width: f32,
    metrics: &dyn Metrics,
) -> Vec<SupportSlot> {
    let row_width = row_width.max(0.0);
    let mut out = Vec::with_capacity(items.len());
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    let mut in_row = 0usize;
    for item in items {
        let w = support_chip_width(item, metrics).min(row_width);
        if in_row > 0 && (in_row >= 2 || x + SUPPORT_CHIP_GAP + w > row_width) {
            x = 0.0;
            y += SUPPORT_CHIP_HEIGHT + SUPPORT_CHIP_GAP;
            in_row = 0;
        }
        let left = if in_row > 0 {
            x + SUPPORT_CHIP_GAP
        } else {
            0.0
        };
        out.push(SupportSlot { x: left, y, w });
        x = left + w;
        in_row += 1;
    }
    out
}

fn support_list_height(slots: &[SupportSlot]) -> f32 {
    match slots.last() {
        Some(last) => last.y + SUPPORT_CHIP_HEIGHT,
        None => 0.0,
    }
}

fn support_section_height(data: &CardData<'_>) -> f32 {
    let list_y = if data.support_rule_visible { 12.0 } else { 8.0 };
    list_y + support_list_height(&data.support_slots) + 3.0
}

pub(super) fn content_height(data: &CardData<'_>, metrics: &dyn Metrics) -> f32 {
    let meta_h = raw_line_height(metrics, metrics.px(Px::Meta), Weight::Medium);
    let body_h = ticker_height(metrics, metrics.px(Px::Body), Weight::Medium);
    let headline_h = ticker_height(metrics, metrics.px(Px::Headline), Weight::DemiBold);
    let header_h = 20.0_f32.max(headline_h).max(meta_h);
    let fact_row_h = CLUE_ICON_SIZE.max(meta_h).max(body_h);

    let mut sections: Vec<f32> = Vec::new();
    if data.header_visible {
        sections.push(header_h);
    }
    if data.divider_visible {
        sections.push(1.0);
    }
    if !data.stand_down {
        let mut facts = 0.0_f32;
        if data.mobility_block_active {
            facts += fact_row_h;
        }
        if data.location_block_active {
            if data.mobility_block_active {
                facts += 6.0;
            }
            facts += fact_row_h;
        }
        sections.push(facts);
    }
    if data.appearance_block_active {
        sections.push(appearance_height(data, metrics));
    }
    let mut total = 0.0_f32;
    for (index, height) in sections.iter().enumerate() {
        if index > 0 {
            total += 6.0;
        }
        total += height;
    }
    if data.show_support {
        total += support_section_height(data);
    }
    total
}

fn stage_glyph_icon(item: &Deployment) -> &'static str {
    match support_phase(&item.stage, &item.unit, &item.direction) {
        "incoming" => "stage-incoming-glyph",
        "on_scene" => "stage-on-scene-glyph",
        "leaving" | "withdrawn" | "outbound_order" => "stage-leaving-glyph",
        "unavailable" => "stage-unavailable-glyph",
        "deploying" => "stage-deploying-glyph",
        _ => "stage-pending-glyph",
    }
}

fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_break = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}') {
            if !in_break {
                out.push(' ');
                in_break = true;
            }
        } else {
            in_break = false;
            out.push(ch);
        }
    }
    out
}

fn ticker_pages(
    text: &str,
    width: f32,
    px: f32,
    weight: Weight,
    metrics: &dyn Metrics,
) -> Vec<String> {
    let width = width.max(1.0);
    let scale = card_text_scale(px);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for ch in text.chars() {
        if !line.is_empty() {
            let mut candidate = line.clone();
            candidate.push(ch);
            if metrics.advance(&candidate, px, weight) * scale > width {
                out.push(std::mem::take(&mut line));
            }
        }
        line.push(ch);
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_ticker(
    tickers: &mut BTreeMap<String, Ticker>,
    layout_settled: bool,
    elements: &mut Vec<Element>,
    key: &str,
    text: &str,
    rect: Rect,
    px: f32,
    weight: Weight,
    color: Color,
    center_short: bool,
    pps: f32,
    metrics: &dyn Metrics,
    now: f64,
    reduced: bool,
    running: bool,
    clip: Option<Rect>,
) {
    if rect.w <= 0.0 {
        return;
    }
    let line = single_line(text);
    let scale = card_text_scale(px);
    let advance = metrics.advance(&line, px, weight) * scale;
    let overflow = (advance.ceil() - rect.w).max(0.0);
    let text_changed = {
        let state = tickers.entry(key.to_owned()).or_default();
        let changed = state.text != line
            || (state.overflow - overflow).abs() > 0.001
            || state.reduced != reduced;
        if changed {
            state.text = line.clone();
            state.overflow = overflow;
            state.started = now;
            state.reduced = reduced;
            state.ready = layout_settled;
            state.page_index = 0;
            state.page_since = now;
        }
        state.ready
    };
    let _ = text_changed;

    let mut offset = 0.0_f32;
    let mut fade = 1.0_f32;
    let mut shown = line.clone();
    if overflow > 0.0 {
        let state = tickers.entry(key.to_owned()).or_default();
        if reduced {
            let pages = ticker_pages(&line, rect.w, px, weight, metrics);
            if pages.len() > 1 && running {
                loop {
                    let index = state.page_index.min(pages.len() - 1);
                    let chars = pages[index].encode_utf16().count() as f64;
                    let interval = (chars * 0.2 + 0.8).max(2.0);
                    if now >= state.page_since + interval {
                        state.page_index = (state.page_index + 1) % pages.len();
                        state.page_since += interval;
                    } else {
                        break;
                    }
                }
            }
            let index = state.page_index.min(pages.len().saturating_sub(1));
            shown = pages.get(index).cloned().unwrap_or_default();
        } else if running {
            if !layout_settled {
                offset = 0.0;
            } else {
                if !state.ready {
                    state.started = now;
                    state.ready = true;
                }
                let scroll_duration = (f64::from(overflow / pps.max(1.0)) * 1000.0)
                    .ceil()
                    .max(1.0)
                    / 1000.0;
                let total = 1.2 + scroll_duration + 1.8;
                let elapsed = (now - state.started).max(0.0);
                let t = elapsed % total;
                if t < 1.2 {
                    offset = 0.0;
                    if elapsed > t + 1e-9 {
                        // 第二轮循环从起点淡入，第一轮开头直接显示。
                        fade = crate::ui_motion::smoothstep((t / 0.25) as f32);
                    }
                } else if t < 1.2 + scroll_duration {
                    offset = (((t - 1.2) / scroll_duration) as f32 * overflow).clamp(0.0, overflow);
                } else {
                    offset = overflow;
                    fade = crate::ui_motion::smoothstep(((total - t) / 0.25) as f32);
                }
            }
        }
    }

    let x_offset = if overflow > 0.0 {
        -offset
    } else if center_short {
        ((rect.w - advance) * 0.5).max(0.0)
    } else {
        0.0
    };
    // 走马灯会把文字往左推，裁剪范围必须收在文字自己的矩形里：否则文字会滑到
    // 左边的小图标（嫌犯头像、地点图标）上面，把图标盖住。
    let clip = clip.map(|area| area.clipped(&rect));
    elements.push(Element::Text(TextRun {
        rect,
        text: shown,
        size: card_font_size(px),
        weight,
        color: color.with_alpha(fade),
        align: Align::Left,
        valign: VAlign::Middle,
        offset_x: x_offset,
        clip,
    }));
}

fn elide_card(
    text: &str,
    max_width: f32,
    metrics: &dyn Metrics,
    px: f32,
    weight: Weight,
) -> String {
    elide(text, max_width, metrics, px, weight)
}

impl Engine {
    fn block_presence(
        &mut self,
        key: &str,
        active: bool,
        now: f64,
        reduced: bool,
        delay_ms: f64,
    ) -> (bool, f32, f32) {
        self.presences
            .entry(key.to_owned())
            .or_default()
            .update(active, now, reduced, delay_ms)
    }

    pub(super) fn fact_motion(
        &mut self,
        key: &str,
        available: bool,
        revision: &str,
        now: f64,
        reduced: bool,
    ) -> (f32, f32, f32) {
        let changed = if available && !revision.is_empty() {
            let changed = self.fact_revisions.get(key).map(String::as_str) != Some(revision);
            self.fact_revisions
                .insert(key.to_owned(), revision.to_owned());
            Some(changed)
        } else {
            None
        };
        self.motions
            .entry(key.to_owned())
            .or_default()
            .update(changed, now, reduced)
    }

    fn ink(&mut self, key: &str, target: Color, now: f64, reduced: bool) -> Color {
        let Some(fade) = self.text_colors.get_mut(key) else {
            self.text_colors.insert(
                key.to_owned(),
                ColorFade {
                    from: target,
                    to: target,
                    start: now,
                    duration: 0.15,
                },
            );
            return target;
        };
        if reduced {
            fade.from = target;
            fade.to = target;
            return target;
        }
        if fade.to != target {
            let current = fade.current(now);
            fade.from = current;
            fade.to = target;
            fade.start = now;
            fade.duration = 0.15;
        }
        fade.current(now)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_status_content(
        &mut self,
        elements: &mut Vec<Element>,
        content: Rect,
        _status: &UpstreamStatus,
        display_time: f64,
        now: f64,
        dt: f64,
        reduced: bool,
        data: &CardData,
    ) {
        let opacity = self.resting_opacity;
        let metrics = data.motion_metrics;
        let motion_deferred = now < self.geometry_hold_until;
        let meta_h = raw_line_height(metrics, metrics.px(Px::Meta), Weight::Medium);
        let body_h = ticker_height(metrics, metrics.px(Px::Body), Weight::Medium);
        let headline_h = ticker_height(metrics, metrics.px(Px::Headline), Weight::DemiBold);
        let heading_h = raw_line_height(metrics, metrics.px(Px::Heading), Weight::DemiBold);
        let header_h = 20.0_f32.max(headline_h).max(meta_h);
        let fact_row_h = CLUE_ICON_SIZE.max(meta_h).max(body_h);
        let band_h = clothing_band_height(metrics);
        let line_h = person_line_height(metrics);

        let (mobility_shown, mobility_level, mobility_lift) = self.block_presence(
            "block:mobility",
            data.mobility_block_active,
            now,
            reduced,
            FACT_ENTER_DELAY_MS,
        );
        let (location_shown, location_level, location_lift) = self.block_presence(
            "block:location",
            data.location_block_active,
            now,
            reduced,
            FACT_ENTER_DELAY_MS,
        );
        let (appearance_shown, appearance_level, appearance_lift) = self.block_presence(
            "block:appearance",
            data.appearance_block_active,
            now,
            reduced,
            FACT_ENTER_DELAY_MS,
        );
        let (support_shown, support_level, support_lift) = self.block_presence(
            "block:support",
            data.show_support,
            now,
            reduced,
            FACT_ENTER_DELAY_MS,
        );

        let pulse = if self.pulse_active && !reduced {
            // 呼吸式明暗（1.2s 一个来回），代替 4 段硬切换，避免闪烁生硬。
            let elapsed = (now - self.wanted_pulse_start.unwrap_or(now)).max(0.0);
            let phase = elapsed * std::f64::consts::TAU / 1.2;
            0.55 + 0.45 * phase.cos() as f32
        } else {
            1.0
        };
        let rail = wanted_rail_tone(data.wanted_state, pulse);

        let mut cursor = content.y;
        let mut placed = false;
        let gap = |cursor: &mut f32, placed: &mut bool| {
            if *placed {
                *cursor += 6.0;
            }
            *placed = true;
        };

        // ---------- Header ----------
        if data.header_visible {
            gap(&mut cursor, &mut placed);
            let revision = format!("[{}|{}]", data.header_title, data.primary_at);
            let (motion_level, motion_lift, _) =
                self.fact_motion("visual", true, &revision, now, reduced);
            let alpha = motion_level * opacity;
            let row_y = cursor + motion_lift;
            let age_text = if data.primary_at >= 0.0 {
                format_age(data.primary_at, display_time)
            } else {
                String::new()
            };
            let age_width = if data.primary_at >= 0.0 {
                metrics.advance(&age_text, metrics.px(Px::Age), Weight::Medium)
            } else {
                0.0
            };
            let badge_text = data.badge_text;
            let badge_w =
                (metrics.advance(badge_text, metrics.px(Px::Age), Weight::DemiBold) + 12.0).ceil();
            let edge_width = badge_w.max(age_width);
            let badge_h = 20.0_f32;
            let badge_rect = Rect::new(
                content.x,
                row_y + (header_h - badge_h) * 0.5,
                badge_w,
                badge_h,
            );
            let outline = wanted_outline(data.wanted_state);
            let badge_fill = if outline {
                None
            } else {
                Some(rail.with_alpha(alpha))
            };
            let badge_stroke = if outline {
                Some(Stroke {
                    color: rail.with_alpha(alpha),
                    width: 1.0,
                })
            } else {
                None
            };
            elements.push(Element::RoundRect {
                rect: badge_rect,
                radius: 0.0,
                fill: badge_fill,
                stroke: badge_stroke,
                dash: None,
            });
            let badge_ink = if outline {
                rail
            } else if data.wanted_state == "inactive" {
                C_WANTED_WHITE
            } else {
                Color::rgb(0x0D, 0x0F, 0x14)
            };
            elements.push(Element::Text(TextRun {
                rect: badge_rect,
                text: badge_text.to_owned(),
                size: card_font_size(metrics.px(Px::Age)),
                weight: Weight::DemiBold,
                color: metrics.ink(InkKind::Prefix, badge_ink.with_alpha(alpha)),
                align: Align::Center,
                valign: VAlign::Middle,
                offset_x: 0.0,
                clip: None,
            }));
            let text_x = content.x + edge_width + 7.0;
            // 上游 headerRow 里年龄标签不可见时不占宽度，标题可以铺到右边缘。
            let age_column = if data.primary_at >= 0.0 {
                edge_width + 7.0
            } else {
                0.0
            };
            let text_w = (content.w - edge_width - 7.0 - age_column).max(0.0);
            let ticker_rect = Rect::new(
                text_x,
                row_y + (header_h - headline_h) * 0.5,
                text_w,
                headline_h,
            );
            let title_color = if data.stand_down {
                C_TEXT2
            } else {
                C_INK_PRIMARY
            };
            draw_ticker(
                &mut self.tickers,
                self.layout_settled,
                elements,
                "header",
                data.header_title,
                ticker_rect,
                metrics.px(Px::Headline),
                Weight::DemiBold,
                metrics.ink(InkKind::Prefix, title_color.with_alpha(alpha)),
                true,
                28.0,
                metrics,
                now,
                reduced,
                true,
                Some(ticker_rect),
            );
            if data.primary_at >= 0.0 {
                elements.push(Element::Text(TextRun {
                    rect: Rect::new(
                        content.right() - edge_width,
                        row_y + (header_h - meta_h) * 0.5,
                        edge_width,
                        meta_h,
                    ),
                    text: age_text,
                    size: card_font_size(metrics.px(Px::Age)),
                    weight: Weight::Medium,
                    color: metrics.ink(
                        InkKind::Prefix,
                        age_ink(data.primary_at, display_time).with_alpha(alpha),
                    ),
                    align: Align::Right,
                    valign: VAlign::Middle,
                    offset_x: 0.0,
                    clip: None,
                }));
            }
            cursor += header_h;
        }

        // ---------- Divider ----------
        if data.divider_visible {
            gap(&mut cursor, &mut placed);
            elements.push(Element::Rect {
                rect: Rect::new(content.x, cursor, content.w, 1.0),
                color: C_DIVIDER.with_alpha(opacity),
            });
            cursor += 1.0;
        }

        // ---------- Facts ----------
        if !data.stand_down {
            gap(&mut cursor, &mut placed);
            let facts_top = cursor;
            if data.mobility_block_active && mobility_shown {
                if let Some(mobility) = data.mobility {
                    let revision = format!(
                        "[{}|{}|{}]",
                        mobility_text(mobility),
                        mobility.color_key,
                        mobility.updated_at
                    );
                    let (m_level, lift, highlight) =
                        self.fact_motion("mobility", true, &revision, now, reduced);
                    let alpha = mobility_level * m_level * opacity;
                    let y = facts_top + mobility_lift + lift;
                    let row = Rect::new(content.x, y, content.w, fact_row_h);
                    let icon_rect = Rect::new(
                        row.x,
                        y + (fact_row_h - CLUE_ICON_SIZE) * 0.5,
                        CLUE_ICON_SIZE,
                        CLUE_ICON_SIZE,
                    );
                    elements.push(Element::Image {
                        rect: icon_rect,
                        name: mobility_icon_name(mobility),
                        alpha: alpha * metrics.ink_alpha(InkKind::Prefix),
                    });
                    let label = if mobility_is_movement(mobility) {
                        "移动"
                    } else {
                        "载具"
                    };
                    let label_w = metrics.advance(label, metrics.px(Px::Meta), Weight::Medium);
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            row.x + CLUE_ICON_SIZE + CLUE_GAP,
                            y + (fact_row_h - meta_h) * 0.5,
                            label_w.max(1.0),
                            meta_h,
                        ),
                        text: label.to_owned(),
                        size: card_font_size(metrics.px(Px::Meta)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, C_TEXT2.with_alpha(alpha)),
                        align: Align::Left,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                    let value_x = row.x + CLUE_ICON_SIZE + CLUE_GAP + label_w + CLUE_GAP;
                    let value_w = (row.right() - value_x).max(0.0);
                    let value_rect =
                        Rect::new(value_x, y + (fact_row_h - body_h) * 0.5, value_w, body_h);
                    if highlight > 0.0 {
                        elements.push(Element::Rect {
                            rect: Rect::new(value_x, value_rect.y, value_w, body_h),
                            color: Color::rgba(1.0, 1.0, 1.0, highlight * alpha),
                        });
                    }
                    let ink = fact_value_ink(mobility.updated_at, display_time);
                    draw_ticker(
                        &mut self.tickers,
                        self.layout_settled,
                        elements,
                        "mobility",
                        &mobility_text(mobility),
                        value_rect,
                        metrics.px(Px::Body),
                        Weight::Medium,
                        metrics.ink(InkKind::Body, ink.with_alpha(alpha)),
                        false,
                        28.0,
                        metrics,
                        now,
                        reduced,
                        true,
                        Some(value_rect),
                    );
                }
            }
            let mut facts_cursor = facts_top;
            if data.mobility_block_active {
                facts_cursor += fact_row_h;
                if data.location_block_active {
                    facts_cursor += 6.0;
                }
            }
            if data.location_block_active && location_shown {
                if let Some(location) = data.location {
                    let revision = format!("[{}|{}]", location.place, location.updated_at);
                    let (m_level, lift, highlight) =
                        self.fact_motion("location", true, &revision, now, reduced);
                    let alpha = location_level * m_level * opacity;
                    let y = facts_cursor + location_lift + lift;
                    let row = Rect::new(content.x, y, content.w, fact_row_h);
                    elements.push(Element::Image {
                        rect: Rect::new(
                            row.x,
                            y + (fact_row_h - CLUE_ICON_SIZE) * 0.5,
                            CLUE_ICON_SIZE,
                            CLUE_ICON_SIZE,
                        ),
                        name: location_icon_name(location),
                        alpha: alpha * metrics.ink_alpha(InkKind::Prefix),
                    });
                    let label = if location.kind == "deployment" {
                        "警力部署点"
                    } else {
                        "已知位置"
                    };
                    let label_w = metrics.advance(label, metrics.px(Px::Meta), Weight::Medium);
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            row.x + CLUE_ICON_SIZE + CLUE_GAP,
                            y + (fact_row_h - meta_h) * 0.5,
                            label_w.max(1.0),
                            meta_h,
                        ),
                        text: label.to_owned(),
                        size: card_font_size(metrics.px(Px::Meta)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, C_TEXT2.with_alpha(alpha)),
                        align: Align::Left,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                    let value_x = row.x + CLUE_ICON_SIZE + CLUE_GAP + label_w + CLUE_GAP;
                    let value_w = (row.right() - value_x).max(0.0);
                    let value_rect =
                        Rect::new(value_x, y + (fact_row_h - body_h) * 0.5, value_w, body_h);
                    if highlight > 0.0 {
                        elements.push(Element::Rect {
                            rect: value_rect,
                            color: Color::rgba(1.0, 1.0, 1.0, highlight * alpha),
                        });
                    }
                    let ink = fact_value_ink(location.updated_at, display_time);
                    draw_ticker(
                        &mut self.tickers,
                        self.layout_settled,
                        elements,
                        "location",
                        &location.place,
                        value_rect,
                        metrics.px(Px::Body),
                        Weight::Medium,
                        metrics.ink(InkKind::Body, ink.with_alpha(alpha)),
                        false,
                        28.0,
                        metrics,
                        now,
                        reduced,
                        true,
                        Some(value_rect),
                    );
                }
            }
            let mut facts_height = if data.mobility_block_active {
                fact_row_h
            } else {
                0.0
            };
            if data.location_block_active {
                if data.mobility_block_active {
                    facts_height += 6.0;
                }
                facts_height += fact_row_h;
            }
            cursor += facts_height;
        }

        // ---------- Appearance ----------
        if data.appearance_block_active {
            gap(&mut cursor, &mut placed);
            let block_h = appearance_height(data, metrics);
            if appearance_shown {
                let block_level = appearance_level;
                let block_opacity = block_level * opacity;
                let block_y = cursor + appearance_lift;
                let header_h = appearance_header_height(data, metrics);

                let threat_revision = data
                    .threat
                    .map(|threat| {
                        format!(
                            "[{}|{}|{}]",
                            threat.label, threat.certainty, threat.updated_at
                        )
                    })
                    .unwrap_or_default();
                let (threat_shown, threat_level, _) = self.block_presence(
                    "threat",
                    data.threat.is_some(),
                    now,
                    reduced,
                    FACT_ENTER_DELAY_MS,
                );
                let (threat_motion, _, _) = self.fact_motion(
                    "threat",
                    data.threat.is_some(),
                    &threat_revision,
                    now,
                    reduced,
                );
                let threat_text = data.threat.map(threat_label).unwrap_or_default();
                let threat_w = if data.threat.is_some() {
                    (metrics.advance(&threat_text, metrics.px(Px::Age), Weight::DemiBold) + 8.0)
                        .ceil()
                } else {
                    0.0
                };
                let identity_text = suspect_label(data.suspects);
                let identity_text = if identity_text.is_empty() {
                    "身份已确认".to_owned()
                } else {
                    identity_text
                };
                let identity_w = if data.identity_header {
                    (metrics.advance(&identity_text, metrics.px(Px::Age), Weight::Medium) + 8.0)
                        .ceil()
                } else {
                    0.0
                };
                let badges_w = (if threat_shown && data.threat.is_some() {
                    threat_w
                } else {
                    0.0
                }) + if data.identity_header {
                    identity_w
                        + if threat_shown && data.threat.is_some() {
                            6.0
                        } else {
                            0.0
                        }
                } else {
                    0.0
                };

                // Suspect pair icon + heading.
                let icon_visible = data.heading_count;
                let heading_x = content.x
                    + if icon_visible {
                        CLUE_ICON_SIZE + CLUE_GAP
                    } else {
                        0.0
                    };
                if icon_visible {
                    elements.push(Element::Image {
                        rect: Rect::new(
                            content.x,
                            block_y + (header_h - CLUE_ICON_SIZE) * 0.5,
                            CLUE_ICON_SIZE,
                            CLUE_ICON_SIZE,
                        ),
                        name: "clue-pair",
                        alpha: block_opacity * metrics.ink_alpha(InkKind::Prefix),
                    });
                }
                let heading_w = (content.right()
                    - heading_x
                    - if badges_w > 0.0 { badges_w + 8.0 } else { 0.0 })
                .max(0.0);
                elements.push(Element::Text(TextRun {
                    rect: Rect::new(
                        heading_x,
                        block_y + (header_h - heading_h) * 0.5,
                        heading_w,
                        heading_h,
                    ),
                    text: elide_card(
                        data.appearance_heading,
                        heading_w,
                        metrics,
                        metrics.px(Px::Heading),
                        Weight::DemiBold,
                    ),
                    size: card_font_size(metrics.px(Px::Heading)),
                    weight: Weight::DemiBold,
                    color: metrics.ink(InkKind::Prefix, C_INK_PRIMARY.with_alpha(block_opacity)),
                    align: Align::Left,
                    valign: VAlign::Middle,
                    offset_x: 0.0,
                    clip: None,
                }));

                // Badges row: right aligned, Chinese baseline lowered by 1px.
                let badge_h = 18.0_f32;
                let badge_center_y = block_y
                    + header_h * 0.5
                    + (metrics.px(Px::Heading) - metrics.px(Px::Age)) * 0.5;
                let badges_x = content.right() - badges_w;
                if threat_shown && data.threat.is_some() {
                    let alpha = threat_level * threat_motion * block_opacity;
                    let rect =
                        Rect::new(badges_x, badge_center_y - badge_h * 0.5, threat_w, badge_h);
                    elements.push(Element::RoundRect {
                        rect,
                        radius: 0.0,
                        fill: Some(C_THREAT_BG.with_alpha(alpha)),
                        stroke: None,
                        dash: None,
                    });
                    elements.push(Element::Text(TextRun {
                        rect,
                        text: threat_text.clone(),
                        size: card_font_size(metrics.px(Px::Age)),
                        weight: Weight::DemiBold,
                        color: metrics.ink(InkKind::Prefix, C_WANTED_WHITE.with_alpha(alpha)),
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                }
                if data.identity_header {
                    let x = badges_x
                        + if threat_shown && data.threat.is_some() {
                            threat_w + 6.0
                        } else {
                            0.0
                        };
                    let rect = Rect::new(x, badge_center_y - badge_h * 0.5, identity_w, badge_h);
                    elements.push(Element::RoundRect {
                        rect,
                        radius: 0.0,
                        fill: None,
                        stroke: Some(Stroke {
                            color: Color::rgba(1.0, 1.0, 1.0, 0.28).with_alpha(block_opacity),
                            width: 1.0,
                        }),
                        dash: None,
                    });
                    elements.push(Element::Text(TextRun {
                        rect,
                        text: identity_text.clone(),
                        size: card_font_size(metrics.px(Px::Age)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, C_TEXT2.with_alpha(block_opacity)),
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                }

                let grid_y = block_y + header_h + 4.0;
                if !data.columns.is_empty() {
                    let cols = data.people_columns.max(1);
                    let cols_n = cols;
                    let target_col_w = if cols_n > 1 {
                        (content.w - 24.0 * (cols_n as f32 - 1.0)) / cols_n as f32
                    } else {
                        content.w
                    };
                    let grid_h = data.people_grid_height;
                    if cols_n > 1 && grid_h > 0.0 {
                        elements.push(Element::Rect {
                            rect: Rect::new(
                                content.x + (target_col_w + 11.5).round(),
                                grid_y + (grid_h * 0.175).round(),
                                1.0,
                                (grid_h * 0.65).round(),
                            ),
                            color: C_DIVIDER.with_alpha(block_opacity),
                        });
                    }
                    let mut people: Vec<PersonModel> = self.people.clone();
                    for person in &mut people {
                        let slot = person.active_slot;
                        let target_x = (slot % cols_n) as f32 * (target_col_w + 24.0);
                        let target_y = person_offset(slot, data.columns, cols_n, metrics);
                        let target_w = target_col_w;
                        if !person.retiring {
                            person.x.step(target_x, dt, reduced, motion_deferred, false);
                            person.y.step(target_y, dt, reduced, motion_deferred, false);
                            person.w.step(target_w, dt, reduced, motion_deferred, false);
                        } else {
                            for damped in [&mut person.x, &mut person.y, &mut person.w] {
                                if !damped.ready {
                                    damped.snap(damped.target);
                                }
                            }
                        }
                    }
                    for person in &people {
                        let key = format!("person:{}", person.column_key);
                        let active = !person.retiring;
                        let (shown, level, _) =
                            self.block_presence(&key, active, now, reduced, PEOPLE_ENTER_DELAY_MS);
                        if !shown {
                            continue;
                        }
                        let slot = person.active_slot;
                        let alpha = level * block_opacity;
                        let content_w = if person.retiring {
                            person.w.value.max(0.0)
                        } else {
                            target_col_w
                        };
                        let center_shift = if person.retiring {
                            0.0
                        } else {
                            ((person.w.value - content_w) * 0.5).round()
                        };
                        let panel_x = content.x
                            + person.x.value
                            + center_shift
                            + if person.retiring { 6.0 } else { 8.0 } * (1.0 - level);
                        let panel_y = grid_y + person.y.value;
                        let person_h =
                            person_block_height(&person.fact, slot, data.columns, metrics);
                        let person_clip = Rect::new(panel_x, panel_y, content_w, person_h.max(1.0));

                        if slot >= cols_n {
                            elements.push(Element::Rect {
                                rect: Rect::new(panel_x, panel_y - 5.0, 40.0, 1.0),
                                color: C_DIVIDER.with_alpha(alpha),
                            });
                        }

                        let mut py = panel_y;
                        let mut parts = 0usize;
                        let title_shown = person_title_visible(&person.fact, slot, data.columns);
                        if title_shown {
                            let title_h = heading_h;
                            let subject = appearance_subject_label(&person.fact.person);
                            let color = if is_dye_marked(&person.fact.person) {
                                dye_title_ink(&person.fact.person, display_time)
                            } else {
                                C_INK_PRIMARY
                            };
                            elements.push(Element::Text(TextRun {
                                rect: Rect::new(panel_x, py, content_w, title_h),
                                text: elide_card(
                                    &subject,
                                    content_w,
                                    metrics,
                                    metrics.px(Px::Heading),
                                    Weight::DemiBold,
                                ),
                                size: card_font_size(metrics.px(Px::Heading)),
                                weight: Weight::DemiBold,
                                color: metrics.ink(InkKind::Prefix, color.with_alpha(alpha)),
                                align: Align::Left,
                                valign: VAlign::Middle,
                                offset_x: 0.0,
                                clip: Some(person_clip),
                            }));
                            py += title_h;
                            parts += 1;
                        }

                        let desc = appearance_text(&person.fact.person);
                        if !desc.is_empty() {
                            if parts > 0 {
                                py += 2.0;
                            }
                            let box_h = line_h;
                            let icon_rect = Rect::new(
                                panel_x,
                                py + (box_h - CLUE_ICON_SIZE) * 0.5,
                                CLUE_ICON_SIZE,
                                CLUE_ICON_SIZE,
                            );
                            elements.push(Element::Image {
                                rect: icon_rect,
                                name: "clue-identity",
                                alpha: alpha * metrics.ink_alpha(InkKind::Prefix),
                            });
                            let tx = panel_x + CLUE_ICON_SIZE + CLUE_GAP;
                            let tw = (content_w - CLUE_ICON_SIZE - CLUE_GAP).max(0.0);
                            let ticker_y = py + (box_h - body_h) * 0.5;
                            let rect = Rect::new(tx, ticker_y, tw, body_h);
                            let updated_at = if person.fact.rows.is_empty() {
                                person.fact.updated_at
                            } else {
                                person
                                    .fact
                                    .rows
                                    .iter()
                                    .map(|row| row.updated_at)
                                    .fold(f64::INFINITY, f64::min)
                            };
                            let ink = fact_value_ink(updated_at, display_time);
                            draw_ticker(
                                &mut self.tickers,
                                self.layout_settled,
                                elements,
                                &format!("person-line:{}", person.column_key),
                                &desc,
                                rect,
                                metrics.px(Px::Body),
                                Weight::Medium,
                                metrics.ink(InkKind::Body, ink.with_alpha(alpha)),
                                false,
                                28.0,
                                metrics,
                                now,
                                reduced,
                                !person.retiring,
                                Some(person_clip),
                            );
                            py += box_h;
                            parts += 1;
                        }

                        if !person.fact.rows.is_empty() {
                            if parts > 0 {
                                py += 2.0;
                            }
                            let area_h = person.fact.rows.len() as f32 * (band_h + 2.0) - 2.0;
                            let subject = &person.fact.subject_id;
                            for row_index in 0..person.fact.rows.len() {
                                let row = &person.fact.rows[row_index];
                                let target_y = (row_index as f32 + 0.5) * area_h
                                    / person.fact.rows.len() as f32
                                    - band_h * 0.5;
                                let y_key = format!("garment:{subject}:{}", row.part);
                                let damped = self.garment_y.entry(y_key).or_default();
                                if person.retiring {
                                    if !damped.ready {
                                        damped.snap(target_y);
                                    }
                                } else {
                                    damped.step(target_y, dt, reduced, motion_deferred, false);
                                }
                                let band_y = py + damped.value;
                                let pkey = format!("garment:{subject}:{}", row.part);
                                let (g_shown, g_level, _) = self.block_presence(
                                    &pkey,
                                    true,
                                    now,
                                    reduced,
                                    FACT_ENTER_DELAY_MS,
                                );
                                if !g_shown {
                                    continue;
                                }
                                let mkey = format!("clothing:{subject}:{}", row.part);
                                let revision = format!(
                                    "[{}|{}|{}]",
                                    row.description, row.color_key, row.updated_at
                                );
                                let (m_level, m_lift, highlight) =
                                    self.fact_motion(&mkey, true, &revision, now, reduced);
                                let garment_alpha = g_level * m_level * alpha;
                                let rect = Rect::new(panel_x, band_y + m_lift, content_w, band_h);
                                if highlight > 0.0 {
                                    elements.push(Element::RoundRect {
                                        rect,
                                        radius: 1.0,
                                        fill: Some(Color::rgba(
                                            1.0,
                                            1.0,
                                            1.0,
                                            highlight * garment_alpha,
                                        )),
                                        stroke: None,
                                        dash: None,
                                    });
                                }
                                let tx = panel_x + CLUE_ICON_SIZE + CLUE_GAP;
                                let tw = (content_w - CLUE_ICON_SIZE - CLUE_GAP).max(0.0);
                                let target =
                                    clothing_ink(&row.color_key, row.updated_at, display_time);
                                let ink = self.ink(&mkey, target, now, reduced);
                                elements.push(Element::Text(TextRun {
                                    rect: Rect::new(tx, rect.y, tw, band_h),
                                    text: elide_card(
                                        &row.description,
                                        tw,
                                        metrics,
                                        metrics.px(Px::Body),
                                        Weight::Medium,
                                    ),
                                    size: card_font_size(metrics.px(Px::Body)),
                                    weight: Weight::Medium,
                                    color: metrics
                                        .ink(InkKind::Body, ink.with_alpha(garment_alpha)),
                                    align: Align::Left,
                                    valign: VAlign::Middle,
                                    offset_x: 0.0,
                                    clip: Some(person_clip),
                                }));
                            }
                        }
                    }
                    self.people = people;
                }
            }
            cursor += block_h;
        }

        // ---------- Support chips ----------
        if data.show_support {
            let rule_y = cursor + 7.0 + support_lift;
            if data.support_rule_visible {
                elements.push(Element::Rect {
                    rect: Rect::new(content.x, rule_y, content.w, 1.0),
                    color: C_DIVIDER.with_alpha(support_level * opacity),
                });
            }
            let list_y = cursor + if data.support_rule_visible { 12.0 } else { 8.0 } + support_lift;
            let mut chips: Vec<ChipModel> = self.chips.clone();
            for chip in &mut chips {
                let slot = data
                    .support_slots
                    .get(
                        chip.active_slot
                            .min(data.support_slots.len().saturating_sub(1)),
                    )
                    .copied()
                    .unwrap_or_default();
                if !chip.retiring {
                    chip.x.step(slot.x, dt, reduced, motion_deferred, false);
                    chip.y.step(slot.y, dt, reduced, motion_deferred, false);
                    chip.w.step(slot.w, dt, reduced, motion_deferred, false);
                } else {
                    if !chip.x.ready {
                        chip.x.snap(slot.x);
                    }
                    if !chip.y.ready {
                        chip.y.snap(slot.y);
                    }
                    if !chip.w.ready {
                        chip.w.snap(slot.w);
                    }
                }
            }
            if support_shown {
                let notice_phase = self.transition.map(|tween| tween.at(now)).unwrap_or(0.0);
                for chip in &chips {
                    let key = format!("chip:{}", chip.unit);
                    let active = !chip.retiring;
                    let (shown, level, dep_lift) =
                        self.block_presence(&key, active, now, reduced, FACT_ENTER_DELAY_MS);
                    if !shown {
                        continue;
                    }
                    let slide = if chip.retiring { 0.0 } else { 6.0 } * (1.0 - level);
                    let chip_x = content.x + chip.x.value + slide;
                    let chip_y = list_y + chip.y.value + dep_lift;
                    let chip_w = chip.w.value;
                    let chip_rect = Rect::new(chip_x, chip_y, chip_w, SUPPORT_CHIP_HEIGHT);
                    let phase =
                        support_phase(&chip.fact.stage, &chip.fact.unit, &chip.fact.direction);
                    let transition_alpha = if self.transition_active()
                        && self
                            .notice
                            .as_ref()
                            .is_some_and(|notice| unit_key(&notice.unit) == chip.unit)
                    {
                        notice_phase
                    } else {
                        level
                    };
                    let dim = if phase == "unavailable" { 0.5 } else { 1.0 };
                    let chip_opacity = transition_alpha * support_level * opacity * dim;
                    if chip_opacity <= 0.001 {
                        continue;
                    }
                    let tone = stage_tone(&chip.fact);
                    let fill_key = format!("chip-fill:{}", chip.unit);
                    let border_key = format!("chip-border:{}", chip.unit);
                    let fill_now = transition_color(
                        &mut self.text_colors,
                        &fill_key,
                        tone,
                        now,
                        reduced,
                        250.0,
                    );
                    let border_now = transition_color(
                        &mut self.text_colors,
                        &border_key,
                        tone,
                        now,
                        reduced,
                        250.0,
                    );
                    let label = stage_label(&chip.fact);
                    let revision =
                        format!("[{}|{}|{}]", label, chip.fact.stage, chip.fact.updated_at);
                    let mkey = format!("deployment:{}", chip.unit);
                    let (m_level, m_lift, _) =
                        self.fact_motion(&mkey, true, &revision, now, reduced);
                    let content_alpha = chip_opacity * m_level;
                    elements.push(Element::RoundRect {
                        rect: chip_rect,
                        radius: 3.0,
                        fill: Some(fill_now.with_alpha(chip_opacity)),
                        stroke: Some(Stroke {
                            color: border_now.with_alpha(chip_opacity),
                            width: 1.0,
                        }),
                        dash: None,
                    });
                    let label_w = metrics.advance(&label, metrics.px(Px::Support), Weight::Medium);
                    let row_w = (chip_rect.w - 10.0)
                        .max(0.0)
                        .min((label_w.ceil() + 21.0).max(0.0));
                    let start_x = chip_rect.x + (chip_rect.w - row_w) * 0.5;
                    let content_y = chip_rect.y + 1.0 + m_lift;
                    elements.push(Element::Image {
                        rect: Rect::new(
                            start_x,
                            content_y + (SUPPORT_CHIP_HEIGHT - 2.0 - CLUE_ICON_SIZE) * 0.5,
                            CLUE_ICON_SIZE,
                            CLUE_ICON_SIZE,
                        ),
                        name: stage_glyph_icon(&chip.fact),
                        alpha: content_alpha * metrics.ink_alpha(InkKind::Prefix),
                    });
                    let label_rect = Rect::new(
                        start_x + CLUE_ICON_SIZE + 4.0,
                        content_y,
                        (row_w - CLUE_ICON_SIZE - 4.0).max(0.0),
                        SUPPORT_CHIP_HEIGHT - 2.0,
                    );
                    let ink = fact_value_ink(chip.fact.updated_at, display_time);
                    elements.push(Element::Text(TextRun {
                        rect: label_rect,
                        text: elide_card(
                            &label,
                            label_rect.w,
                            metrics,
                            metrics.px(Px::Support),
                            Weight::Medium,
                        ),
                        size: card_font_size(metrics.px(Px::Support)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, ink.with_alpha(content_alpha)),
                        align: Align::Left,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(chip_rect),
                    }));
                }
            }
            self.chips = chips;
        }
        let _ = (cursor, placed);
        self.layout_settled = !self.layout_animating();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::police_status::upstream::scene::Metrics;

    struct FakeMetrics;

    impl Metrics for FakeMetrics {
        fn advance(&self, text: &str, size: f32, _weight: Weight) -> f32 {
            text.chars()
                .map(|ch| if ch.is_ascii() { size * 0.55 } else { size })
                .sum()
        }

        fn line_height(&self, size: f32, _weight: Weight) -> f32 {
            (size * 1.32).round().max(1.0)
        }
    }

    /// 走马灯文字只能在自己的矩形里滚动，不能滑到左边的小图标上。
    #[test]
    fn ticker_text_is_clipped_to_its_own_rect() {
        let mut tickers = BTreeMap::new();
        let mut elements: Vec<Element> = Vec::new();
        let rect = Rect::new(40.0, 0.0, 100.0, 20.0);
        // 调用方给了一个很宽的裁剪范围（整列），走马灯照样不能越过文字矩形。
        let wide = Rect::new(0.0, 0.0, 300.0, 100.0);
        draw_ticker(
            &mut tickers,
            true,
            &mut elements,
            "person-line",
            "很长很长很长很长很长很长很长很长很长很长的描述文字",
            rect,
            14.0,
            Weight::Medium,
            Color::rgba(1.0, 1.0, 1.0, 1.0),
            false,
            28.0,
            &FakeMetrics,
            0.0,
            false,
            true,
            Some(wide),
        );
        let run = elements
            .iter()
            .find_map(|element| match element {
                Element::Text(run) => Some(run.clone()),
                _ => None,
            })
            .expect("ticker must draw a text run");
        let clip = run.clip.expect("ticker text must be clipped");
        assert!(
            clip.x >= rect.x - 0.01,
            "走马灯不能越过文字左边界（小图标会被盖住）：clip {:?} rect {:?}",
            clip,
            rect
        );
        assert!((clip.w - rect.w).abs() < 0.01, "裁剪宽度应等于文字宽度");
    }
}
