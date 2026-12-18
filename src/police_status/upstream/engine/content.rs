//! 状态卡内部排版与元素生成（执行 `build_status_content`）。

use super::*;

pub(super) fn content_height(data: &CardData, metrics: &dyn Metrics) -> f32 {
    let _ = metrics;
    let mut blocks: Vec<f32> = Vec::new();
    if data.header_visible {
        let line_h = if data.merge {
            data.body_h
        } else {
            data.headline_h
        };
        blocks.push(line_h.ceil().max(18.0));
    }
    if data.search_detail_visible {
        blocks.push(data.meta_h.ceil().max(14.0));
    }
    if data.divider_visible {
        blocks.push(1.0);
    }
    let mut facts = 0.0_f32;
    if data.mobility_block_active {
        facts += data.body_h.ceil().max(14.0);
    }
    if data.location_block_active {
        if data.mobility_block_active {
            facts += 5.0;
        }
        facts += data.body_h.ceil().max(14.0);
    }
    if !data.stand_down {
        blocks.push(facts);
    }
    if data.appearance_block_active {
        blocks.push(appearance_block_height(data));
    }
    let mut total = 0.0_f32;
    for (index, height) in blocks.iter().enumerate() {
        if index > 0 {
            total += 7.0;
        }
        total += height;
    }
    // 上游 chipsSection 与 statusBody 同级（statusContent spacing 为 0），
    // 支撑区的 7px 间距在 supportList 内部，不再另加块间距。
    if data.show_support {
        total += 7.0 + support_list_height(data) + 3.0;
    }
    total
}

fn support_list_height(data: &CardData) -> f32 {
    let mut height = 0.0_f32;
    if data.suspects_chip {
        height += data.chip_height + 6.0;
    }
    if !data.deployment_items.is_empty() {
        let rows = (data.deployment_items.len() as f32 / data.support_chip_columns).ceil();
        height += rows * (data.chip_height + 6.0) - 6.0;
    }
    height
}

pub(super) fn appearance_block_height(data: &CardData) -> f32 {
    let header_h = 18.0_f32
        .max(data.meta_h)
        .max(if data.threat.is_some() {
            data.chip_height
        } else {
            0.0
        })
        .max(if data.identity_header {
            data.small_badge_height
        } else {
            0.0
        });
    header_h
        + if data.columns.is_empty() {
            0.0
        } else {
            4.0 + data.people_grid_height
        }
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
        status: &UpstreamStatus,
        display_time: f64,
        now: f64,
        dt: f64,
        reduced: bool,
        data: &CardData,
    ) {
        // 上游 `statusRestingOpacity` 不因减少动态效果而改变。
        let opacity = self.resting_opacity;
        let fade = |color: Color| color;
        let metrics = data.motion_metrics;
        let motion_deferred = now < self.geometry_hold_until;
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
        let mut cursor = content.y;
        let mut placed = false;
        let pulse = if self.pulse_active && !reduced {
            let elapsed = now - self.wanted_pulse_start.unwrap_or(now);
            let step = ((elapsed / 0.25).floor() as usize) % 4;
            [1.0_f32, 0.5, 0.0, 0.5][step]
        } else {
            1.0
        };
        let rail = wanted_rail_tone(data.wanted_state, pulse);
        let plate_stroke = tint_alpha(rail, 0.62);

        // ---------- Header ----------
        if data.header_visible {
            let line_h = if data.merge {
                data.body_h
            } else {
                data.headline_h
            };
            let row_h = line_h.ceil().max(18.0);
            let revision = format!(
                "[{}|{}|{}]",
                data.header,
                data.primary_at,
                if data.merge {
                    data.search_obj
                        .map(|search| search.updated_at)
                        .unwrap_or(-1.0)
                } else {
                    -1.0
                }
            );
            let (motion_level, motion_lift, _highlight) =
                self.fact_motion("visual", true, &revision, now, reduced);
            let alpha = motion_level * opacity;
            let row = Rect::new(content.x, cursor + motion_lift, content.w, row_h);
            let edge = data.header_edge.max(18.0);
            let icon_size = 18.0_f32;
            let icon_x = row.x;
            let icon_y = row.y + (row_h - icon_size) * 0.5;
            let icon_state = visual_icon_state(status, display_time);
            draw_header_icon(
                elements,
                icon_state,
                icon_x,
                icon_y,
                icon_size,
                rail.with_alpha(alpha),
            );
            let text_x = row.x + edge + 7.0;
            let text_w = (row.w - 2.0 * edge - 14.0).max(0.0);
            let font_size = if data.merge { PX_BODY } else { PX_HEADLINE };
            let line = if data.merge {
                data.body_h
            } else {
                data.headline_h
            };
            elements.push(Element::Text(TextRun {
                rect: Rect::new(text_x, row.y + (row_h - line) * 0.5, text_w, line),
                text: elide(data.header, text_w, metrics, font_size, Weight::Medium),
                size: font_size,
                weight: Weight::Medium,
                color: fade(if data.stand_down {
                    C_INK_SECONDARY
                } else {
                    C_INK_PRIMARY
                })
                .with_alpha(alpha),
                align: Align::Center,
                valign: VAlign::Middle,
                offset_x: 0.0,
                clip: None,
            }));
            if data.primary_at >= 0.0 {
                let age_text = format_age(data.primary_at, display_time);
                elements.push(Element::Text(TextRun {
                    rect: Rect::new(
                        row.right() - edge,
                        row.y + (row_h - data.meta_h) * 0.5,
                        edge,
                        data.meta_h,
                    ),
                    text: age_text,
                    size: PX_META,
                    weight: Weight::Medium,
                    color: fade(age_ink(data.primary_at, display_time)).with_alpha(alpha),
                    align: Align::Right,
                    valign: VAlign::Middle,
                    offset_x: 0.0,
                    clip: None,
                }));
            }
            cursor += row_h;
            placed = true;
        }

        // ---------- Search detail（上游 policeSearchDetail） ----------
        if data.search_detail_visible {
            if placed {
                cursor += 7.0;
            }
            let row_h = data.meta_h.ceil().max(14.0);
            let revision = format!(
                "[{}|{}]",
                data.search_detail,
                data.search_obj
                    .map(|search| search.updated_at)
                    .unwrap_or(-1.0)
            );
            let (motion_level, motion_lift, _highlight) =
                self.fact_motion("search", true, &revision, now, reduced);
            let alpha = motion_level * opacity;
            let ink = data
                .search_obj
                .map(|search| fact_value_ink(search.updated_at, display_time))
                .unwrap_or(C_INK_SECONDARY);
            elements.push(Element::Text(TextRun {
                rect: Rect::new(content.x, cursor + motion_lift, content.w, row_h),
                text: elide(
                    data.search_detail,
                    content.w,
                    metrics,
                    PX_META,
                    Weight::Medium,
                ),
                size: PX_META,
                weight: Weight::Medium,
                color: fade(ink).with_alpha(alpha),
                align: Align::Center,
                valign: VAlign::Middle,
                offset_x: 0.0,
                clip: None,
            }));
            cursor += row_h;
            placed = true;
        }

        // ---------- Divider ----------
        if data.divider_visible {
            if placed {
                cursor += 7.0;
            }
            elements.push(Element::Rect {
                rect: Rect::new(content.x, cursor, content.w, 1.0),
                color: C_DIVIDER.with_alpha(opacity),
            });
            cursor += 1.0;
            placed = true;
        }

        // ---------- Facts ----------
        if !data.stand_down {
            if placed {
                cursor += 7.0;
            }
            let row_h = data.body_h.ceil().max(14.0);
            if data.mobility_block_active {
                if let Some(mobility) = data.mobility {
                    if mobility_shown {
                        let level = mobility_level;
                        let block_lift = mobility_lift;
                        let revision = format!(
                            "[{}|{}|{}]",
                            mobility_text(mobility),
                            mobility.color_key,
                            mobility.updated_at
                        );
                        let (motion_level, lift, highlight) =
                            self.fact_motion("mobility", true, &revision, now, reduced);
                        let alpha = level * motion_level * opacity;
                        let y = cursor + block_lift + lift;
                        let row = Rect::new(content.x, y, content.w, row_h);
                        let is_foot = mobility.mode == "foot" || is_airborne(mobility);
                        elements.push(Element::Text(TextRun {
                            rect: Rect::new(row.x, y, LABEL_COLUMN_WIDTH, row_h),
                            text: if is_foot { "移动" } else { "载具" }.to_owned(),
                            size: PX_META,
                            weight: Weight::Medium,
                            color: fade(C_INK_MUTED).with_alpha(alpha),
                            align: Align::Center,
                            valign: VAlign::Middle,
                            offset_x: 0.0,
                            clip: None,
                        }));
                        let glyph_x = row.x + LABEL_COLUMN_WIDTH + FACT_GAP;
                        let glyph_rect =
                            Rect::new(glyph_x, y + (row_h - 14.0) * 0.5, GLYPH_COLUMN_WIDTH, 14.0);
                        let mode_key = if is_airborne(mobility) {
                            "aircraft"
                        } else if mobility.mode.is_empty() {
                            "car"
                        } else {
                            mobility.mode.as_str()
                        };
                        draw_mobility_glyph(
                            elements,
                            mode_key,
                            glyph_rect,
                            fade(C_INK_SECONDARY).with_alpha(alpha),
                        );
                        let value_x = glyph_x + GLYPH_COLUMN_WIDTH + FACT_GAP;
                        let value_w = (row.right() - value_x).max(0.0);
                        let value_rect = Rect::new(value_x, y, value_w, row_h);
                        if highlight > 0.0 {
                            elements.push(Element::RoundRect {
                                rect: value_rect,
                                radius: 1.0,
                                fill: Some(Color::rgba(1.0, 1.0, 1.0, highlight * alpha)),
                                stroke: None,
                                dash: None,
                            });
                        }
                        let target = mobility_color(mobility, display_time);
                        let ink = self.ink("mobility", target, now, reduced);
                        elements.push(Element::Text(TextRun {
                            rect: value_rect,
                            text: elide(
                                &mobility_text(mobility),
                                value_w,
                                metrics,
                                PX_BODY,
                                Weight::Medium,
                            ),
                            size: PX_BODY,
                            weight: Weight::Medium,
                            color: fade(ink).with_alpha(alpha),
                            align: Align::Center,
                            valign: VAlign::Middle,
                            offset_x: 0.0,
                            clip: None,
                        }));
                        cursor += row_h;
                    }
                }
            }
            if data.location_block_active {
                if let Some(location) = data.location {
                    if location_shown {
                        let level = location_level;
                        let block_lift = location_lift;
                        if data.mobility_block_active {
                            cursor += 5.0;
                        }
                        let revision = format!("[{}|{}]", location.place, location.updated_at);
                        let (motion_level, lift, highlight) =
                            self.fact_motion("location", true, &revision, now, reduced);
                        let alpha = level * motion_level * opacity;
                        let y = cursor + block_lift + lift;
                        let row = Rect::new(content.x, y, content.w, row_h);
                        let kind =
                            location_kind(Some(location), is_visual_lost(status, display_time));
                        let last_seen = kind == "last";
                        let fresh_sensor =
                            is_fresh_enough(location.updated_at, display_time, FACT_EXPIRE)
                                && matches!(kind, "tracker" | "cctv");
                        let accent = if fresh_sensor {
                            C_TRACKER
                        } else if last_seen {
                            C_INK_SECONDARY
                        } else {
                            C_INK_MUTED
                        };
                        let label = if location.kind == "deployment" {
                            "警力部署点"
                        } else {
                            "已知位置"
                        };
                        elements.push(Element::Text(TextRun {
                            rect: Rect::new(row.x, y, LABEL_COLUMN_WIDTH, row_h),
                            text: label.to_owned(),
                            size: PX_META,
                            weight: Weight::Medium,
                            color: fade(accent).with_alpha(alpha),
                            align: Align::Center,
                            valign: VAlign::Middle,
                            offset_x: 0.0,
                            clip: None,
                        }));
                        let glyph_x = row.x + LABEL_COLUMN_WIDTH + FACT_GAP;
                        draw_pin_glyph(
                            elements,
                            glyph_x,
                            y + (row_h - 14.0) * 0.5,
                            fade(accent).with_alpha(alpha),
                        );
                        let value_x = glyph_x + GLYPH_COLUMN_WIDTH + FACT_GAP;
                        let value_w = (row.right() - value_x).max(0.0);
                        let value_rect = Rect::new(value_x, y, value_w, row_h);
                        if highlight > 0.0 {
                            elements.push(Element::RoundRect {
                                rect: value_rect,
                                radius: 1.0,
                                fill: Some(Color::rgba(1.0, 1.0, 1.0, highlight * alpha)),
                                stroke: None,
                                dash: None,
                            });
                        }
                        let ticker_text = single_line(&location.place);
                        let full_width = metrics.advance(&ticker_text, PX_BODY, Weight::Medium);
                        let overflow = (full_width.ceil() - value_w).max(0.0);
                        let text_changed = self.ticker.text != ticker_text
                            || (self.ticker.overflow - overflow).abs() > 0.5
                            || self.ticker.reduced != reduced;
                        if text_changed {
                            self.ticker = Ticker {
                                text: ticker_text.clone(),
                                overflow,
                                started: now,
                                reduced,
                            };
                            self.ticker_layout_ready = self.layout_settled;
                        }
                        let ink = fact_value_ink(location.updated_at, display_time);
                        if overflow > 0.0 {
                            let pages = ticker_pages(&ticker_text, value_w, metrics);
                            let elapsed = (now - self.ticker.started).max(0.0);
                            if reduced {
                                let index = reduced_ticker_page(&pages, elapsed);
                                elements.push(Element::Text(TextRun {
                                    rect: value_rect,
                                    text: pages.get(index).cloned().unwrap_or_default(),
                                    size: PX_BODY,
                                    weight: Weight::Medium,
                                    color: fade(ink).with_alpha(alpha),
                                    align: Align::Left,
                                    valign: VAlign::Middle,
                                    offset_x: 0.0,
                                    clip: Some(value_rect),
                                }));
                            } else {
                                let pps = 28.0_f32;
                                let start_pause = 1.2_f64;
                                let end_pause = 1.8_f64;
                                let scroll_duration =
                                    (f64::from(overflow / pps) * 1000.0).ceil().max(1.0) / 1000.0;
                                let total = start_pause + scroll_duration + end_pause;
                                let offset = if !self.layout_settled {
                                    0.0
                                } else {
                                    if !self.ticker_layout_ready {
                                        self.ticker.started = now;
                                        self.ticker_layout_ready = true;
                                    }
                                    let elapsed = (now - self.ticker.started).max(0.0);
                                    let t = elapsed % total;
                                    if t < start_pause {
                                        0.0
                                    } else if t < start_pause + scroll_duration {
                                        (((t - start_pause) / scroll_duration) as f32 * overflow)
                                            .min(overflow)
                                    } else {
                                        overflow
                                    }
                                };
                                elements.push(Element::Text(TextRun {
                                    rect: value_rect,
                                    text: ticker_text.clone(),
                                    size: PX_BODY,
                                    weight: Weight::Medium,
                                    color: fade(ink).with_alpha(alpha),
                                    align: Align::Left,
                                    valign: VAlign::Middle,
                                    offset_x: -offset,
                                    clip: Some(value_rect),
                                }));
                            }
                        } else {
                            elements.push(Element::Text(TextRun {
                                rect: value_rect,
                                text: elide(
                                    &ticker_text,
                                    value_w,
                                    metrics,
                                    PX_BODY,
                                    Weight::Medium,
                                ),
                                size: PX_BODY,
                                weight: Weight::Medium,
                                color: fade(ink).with_alpha(alpha),
                                align: Align::Center,
                                valign: VAlign::Middle,
                                offset_x: 0.0,
                                clip: Some(value_rect),
                            }));
                        }
                        cursor += row_h;
                    }
                }
            }
            placed = true;
        }

        // ---------- Appearance ----------
        if data.appearance_block_active {
            if placed {
                cursor += 7.0;
            }
            let block_shown = appearance_shown;
            let block_level = appearance_level;
            let block_lift = appearance_lift;
            let block_h = appearance_block_height(data);
            if block_shown {
                let header_h = 18.0_f32
                    .max(data.meta_h)
                    .max(if data.threat.is_some() {
                        data.chip_height
                    } else {
                        0.0
                    })
                    .max(if data.identity_header {
                        data.small_badge_height
                    } else {
                        0.0
                    });
                let y = cursor + block_lift;
                let header_rect = Rect::new(content.x, y, content.w, header_h);
                draw_shirt_glyph(
                    elements,
                    content.x,
                    y + (header_h - 14.0) * 0.5,
                    fade(C_INK_MUTED).with_alpha(block_level * opacity),
                );
                let threat_revision = data
                    .threat
                    .map(|threat| {
                        format!(
                            "[{}|{}|{}]",
                            threat.label, threat.certainty, threat.updated_at
                        )
                    })
                    .unwrap_or_default();
                let (threat_shown, threat_level, _threat_lift) = self.block_presence(
                    "threat",
                    data.threat.is_some(),
                    now,
                    reduced,
                    FACT_ENTER_DELAY_MS,
                );
                let (threat_motion_level, _, _threat_highlight) = self.fact_motion(
                    "threat",
                    data.threat.is_some(),
                    &threat_revision,
                    now,
                    reduced,
                );
                let threat_label = data
                    .threat
                    .map(|threat| threat.label.clone())
                    .unwrap_or_default();
                let threat_w = if data.threat.is_some() {
                    metrics.advance(&threat_label, PX_META, Weight::Medium) + 12.0
                } else {
                    0.0
                };
                let identity_label = data
                    .suspects
                    .map(|suspects| {
                        if suspects.label.is_empty() {
                            "身份已确认".to_owned()
                        } else {
                            suspects.label.clone()
                        }
                    })
                    .unwrap_or_else(|| "身份已确认".to_owned());
                let identity_w = if data.identity_header {
                    metrics.advance(&identity_label, SMALL_META, Weight::Medium) + 10.0
                } else {
                    0.0
                };
                let badges_w = (if data.threat.is_some() { threat_w } else { 0.0 })
                    + if data.identity_header {
                        identity_w
                    } else {
                        0.0
                    }
                    + if data.threat.is_some() && data.identity_header {
                        7.0
                    } else {
                        0.0
                    };
                let title_w = (header_rect.w - 2.0 * badges_w.max(18.0) - 14.0).max(0.0);
                elements.push(Element::Text(TextRun {
                    rect: Rect::new(
                        content.x + (content.w - title_w) * 0.5,
                        y + (header_h - data.meta_h) * 0.5,
                        title_w,
                        data.meta_h,
                    ),
                    text: elide("警方掌握的外观", title_w, metrics, PX_META, Weight::Medium),
                    size: PX_META,
                    weight: Weight::Medium,
                    color: fade(C_INK_MUTED).with_alpha(block_level * opacity),
                    align: Align::Center,
                    valign: VAlign::Middle,
                    offset_x: 0.0,
                    clip: None,
                }));
                let threat_x = header_rect.right() - badges_w;
                if data.threat.is_some() && threat_shown {
                    let chip_rect = Rect::new(
                        threat_x,
                        y + (header_h - data.chip_height) * 0.5,
                        threat_w,
                        data.chip_height,
                    );
                    let confirmed = data
                        .threat
                        .is_some_and(|threat| threat.certainty == "confirmed");
                    let alpha = threat_level * threat_motion_level * block_level * opacity;
                    elements.push(Element::RoundRect {
                        rect: chip_rect,
                        radius: 1.0,
                        fill: Some(
                            (if confirmed {
                                tint_alpha(C_WANTED_RED, 0.20)
                            } else {
                                Color::rgba(1.0, 1.0, 1.0, 0.06)
                            })
                            .with_alpha(alpha),
                        ),
                        stroke: Some(Stroke {
                            color: (if confirmed {
                                C_WANTED_RED
                            } else {
                                plate_stroke
                            })
                            .with_alpha(alpha),
                            width: 1.0,
                        }),
                        dash: None,
                    });
                    let ink = fact_value_ink(
                        data.threat
                            .map(|threat| threat.updated_at)
                            .unwrap_or(display_time),
                        display_time,
                    );
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            chip_rect.x + 6.0,
                            chip_rect.y,
                            (chip_rect.w - 12.0).max(0.0),
                            chip_rect.h,
                        ),
                        text: elide(
                            &threat_label,
                            (chip_rect.w - 12.0).max(0.0),
                            metrics,
                            PX_META,
                            Weight::Medium,
                        ),
                        size: PX_META,
                        weight: Weight::Medium,
                        color: fade(ink).with_alpha(alpha),
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                }
                if data.identity_header {
                    let badge_rect = Rect::new(
                        header_rect.right() - identity_w,
                        y + (header_h - data.small_badge_height) * 0.5,
                        identity_w,
                        data.small_badge_height,
                    );
                    elements.push(Element::RoundRect {
                        rect: badge_rect,
                        radius: 1.0,
                        fill: Some(
                            Color::rgba(1.0, 1.0, 1.0, 0.06).with_alpha(block_level * opacity),
                        ),
                        stroke: Some(Stroke {
                            color: plate_stroke.with_alpha(block_level * opacity),
                            width: 1.0,
                        }),
                        dash: None,
                    });
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            badge_rect.x + 5.0,
                            badge_rect.y,
                            (badge_rect.w - 10.0).max(0.0),
                            badge_rect.h,
                        ),
                        text: identity_label,
                        size: SMALL_META,
                        weight: Weight::Medium,
                        color: fade(C_INK_SECONDARY).with_alpha(block_level * opacity),
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: None,
                    }));
                }
                let grid_y = y + header_h + 4.0;
                if !data.columns.is_empty() {
                    let cols = data.columns.len().min(2).max(1) as f32;
                    let cols_n = cols as usize;
                    let target_col_w = (content.w - (cols - 1.0) * 24.0) / cols;
                    let any_subject = data
                        .columns
                        .iter()
                        .any(|column| !appearance_subject_label(&column.person).is_empty());
                    let col_h = if data.clothing_count > 0 {
                        data.clothing_count as f32 * (data.fabric_band_height + 2.0) - 2.0
                    } else {
                        data.body_h.ceil()
                    };
                    let row_height = (if any_subject {
                        data.meta_h.ceil() + 2.0
                    } else {
                        0.0
                    }) + col_h;
                    let mut people: Vec<PersonModel> = self.people.clone();
                    let dt = dt;
                    for person in &mut people {
                        let slot = person.active_slot;
                        let target_x = (slot % cols_n) as f32 * (target_col_w + 24.0);
                        let target_y = (slot / cols_n) as f32 * (row_height + 8.0);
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
                        let (shown, level, _lift) =
                            self.block_presence(&key, active, now, reduced, PEOPLE_ENTER_DELAY_MS);
                        if !shown {
                            continue;
                        }
                        let slot = person.active_slot;
                        let alpha = level * block_level * opacity;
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
                            + (if person.retiring { 6.0 } else { 8.0 }) * (1.0 - level);
                        let panel_y = grid_y + person.y.value;
                        let subject = appearance_subject_label(&person.fact.person);
                        let has_subject = !subject.is_empty();
                        let description_text = if person.fact.rows.is_empty() {
                            appearance_text(&person.fact.person)
                        } else {
                            String::new()
                        };
                        let mut content_h = 2.0_f32;
                        if has_subject {
                            content_h += data.meta_h + 2.0;
                        }
                        if person.fact.rows.is_empty() {
                            if !description_text.is_empty() {
                                content_h += data.body_h + 2.0;
                            }
                        } else if data.clothing_count > 0 {
                            content_h +=
                                data.clothing_count as f32 * (data.fabric_band_height + 2.0) - 2.0;
                        }
                        let person_clip =
                            Rect::new(panel_x, panel_y, content_w, content_h.max(1.0));
                        if slot % 2 == 1 {
                            elements.push(Element::Rect {
                                rect: Rect::new(panel_x - 12.0, panel_y, 1.0, content_h),
                                color: C_DIVIDER.with_alpha(alpha),
                            });
                        }
                        let mut py_cursor = panel_y + 2.0;
                        if has_subject {
                            let person = &person.fact.person;
                            let color = if person.dye_marked || person.marking.contains("染料") {
                                dye_title_ink(person, display_time)
                            } else {
                                C_INK_SECONDARY
                            };
                            elements.push(Element::Text(TextRun {
                                rect: Rect::new(panel_x, py_cursor, content_w, data.meta_h),
                                text: elide(&subject, content_w, metrics, PX_META, Weight::Medium),
                                size: PX_META,
                                weight: Weight::Medium,
                                color: fade(color).with_alpha(alpha),
                                align: Align::Center,
                                valign: VAlign::Middle,
                                offset_x: 0.0,
                                clip: Some(person_clip),
                            }));
                            py_cursor += data.meta_h + 2.0;
                        }
                        if person.fact.rows.is_empty() {
                            if !description_text.is_empty() {
                                let ink = fact_value_ink(person.fact.updated_at, display_time);
                                elements.push(Element::Text(TextRun {
                                    rect: Rect::new(panel_x, py_cursor, content_w, data.body_h),
                                    text: elide(
                                        &description_text,
                                        content_w,
                                        metrics,
                                        PX_BODY,
                                        Weight::Medium,
                                    ),
                                    size: PX_BODY,
                                    weight: Weight::Medium,
                                    color: fade(ink).with_alpha(alpha),
                                    align: Align::Center,
                                    valign: VAlign::Middle,
                                    offset_x: 0.0,
                                    clip: Some(person_clip),
                                }));
                            }
                        } else if data.clothing_count > 0 {
                            let area_h =
                                data.clothing_count as f32 * (data.fabric_band_height + 2.0) - 2.0;
                            for absent in ["headgear", "top", "fullBody", "bottom"] {
                                if !person.fact.rows.iter().any(|row| row.part == absent) {
                                    let key =
                                        format!("garment:{}:{absent}", person.fact.subject_id);
                                    self.garment_y.entry(key).or_insert_with(|| {
                                        let mut damped = Damped::default();
                                        damped.snap(0.0);
                                        damped
                                    });
                                }
                            }
                            for part_key in ["headgear", "top", "fullBody", "bottom"] {
                                let Some(row_index) =
                                    person.fact.rows.iter().position(|row| row.part == part_key)
                                else {
                                    continue;
                                };
                                let row = &person.fact.rows[row_index];
                                let gkey =
                                    format!("garment:{}:{}", person.fact.subject_id, row.part);
                                let (g_shown, g_level, _g_lift) = self.block_presence(
                                    &gkey,
                                    true,
                                    now,
                                    reduced,
                                    FACT_ENTER_DELAY_MS,
                                );
                                let target_y = (row_index as f32 + 0.5) * area_h
                                    / person.fact.rows.len() as f32
                                    - data.fabric_band_height * 0.5;
                                let y_key =
                                    format!("garment:{}:{}", person.fact.subject_id, row.part);
                                let damped = self.garment_y.entry(y_key).or_default();
                                if person.retiring {
                                    if !damped.ready {
                                        damped.snap(target_y);
                                    }
                                } else {
                                    damped.step(target_y, dt, reduced, motion_deferred, false);
                                }
                                let band_y = py_cursor + damped.value;
                                if !g_shown {
                                    continue;
                                }
                                let mkey =
                                    format!("clothing:{}:{}", person.fact.subject_id, row.part);
                                let revision = format!(
                                    "[{}|{}|{}]",
                                    row.description, row.color_key, row.updated_at
                                );
                                let (m_level, m_lift, highlight) =
                                    self.fact_motion(&mkey, true, &revision, now, reduced);
                                let rect = Rect::new(
                                    panel_x,
                                    band_y + m_lift,
                                    content_w,
                                    data.fabric_band_height,
                                );
                                let garment_alpha = g_level * m_level * alpha;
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
                                let target =
                                    clothing_ink(&row.color_key, row.updated_at, display_time);
                                let ink = self.ink(&mkey, target, now, reduced);
                                elements.push(Element::Text(TextRun {
                                    rect,
                                    text: elide(
                                        &row.description,
                                        content_w,
                                        metrics,
                                        PX_BODY,
                                        Weight::Medium,
                                    ),
                                    size: PX_BODY,
                                    weight: Weight::Medium,
                                    color: fade(ink).with_alpha(garment_alpha),
                                    align: Align::Center,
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
            placed = true;
        }

        // ---------- Support chips ----------
        if data.show_support {
            // 上游 chipsSection 与 statusBody 同级：块间距为 0，7px 来自 supportList 的 y。
            let block_shown = support_shown;
            let block_level = support_level;
            let block_lift = support_lift;
            let cols = data.support_chip_columns.max(1.0) as usize;
            let unit_w = (content.w - 6.0 * (cols as f32 - 1.0)) / cols as f32;
            let list_y = cursor + 7.0 + block_lift;
            let suspects_h = if data.suspects_chip {
                data.chip_height + 6.0
            } else {
                0.0
            };
            let grid_y = list_y + suspects_h;
            if block_shown && data.suspects_chip {
                // 通用嫌犯芯片（上游 policeSuspectsChip）：居中、无图标列。
                let text = data.suspects_chip_text;
                let revision = data
                    .suspects
                    .map(|suspects| {
                        format!(
                            "[{}|{}|{}]",
                            suspects.state, suspects.label, suspects.updated_at
                        )
                    })
                    .unwrap_or_default();
                let (m_level, m_lift, _highlight) =
                    self.fact_motion("suspects", data.suspects.is_some(), &revision, now, reduced);
                let width = metrics.advance(text, PX_META, Weight::Medium).ceil() + 14.0;
                let chip_x = content.x + (content.w - width) * 0.5;
                let chip_rect = Rect::new(chip_x, list_y + m_lift, width, data.chip_height);
                let alpha = m_level * block_level * opacity;
                elements.push(Element::RoundRect {
                    rect: chip_rect,
                    radius: 1.0,
                    fill: Some(Color::rgba(1.0, 1.0, 1.0, 0.06).with_alpha(alpha)),
                    stroke: Some(Stroke {
                        color: Color::rgba(1.0, 1.0, 1.0, 0.24).with_alpha(alpha),
                        width: 1.0,
                    }),
                    dash: None,
                });
                elements.push(Element::Text(TextRun {
                    rect: Rect::new(
                        chip_rect.x + 7.0,
                        chip_rect.y,
                        (width - 14.0).max(0.0),
                        data.chip_height,
                    ),
                    text: (*text).to_owned(),
                    size: PX_META,
                    weight: Weight::Medium,
                    color: fade(C_INK_SECONDARY).with_alpha(alpha),
                    align: Align::Center,
                    valign: VAlign::Middle,
                    offset_x: 0.0,
                    clip: None,
                }));
            }
            let notice_phase = self.transition.map(|tween| tween.at(now)).unwrap_or(0.0);
            let mut chips: Vec<ChipModel> = self.chips.clone();
            for chip in &mut chips {
                let target_x = (chip.active_slot % cols) as f32 * (unit_w + 6.0);
                let target_y = (chip.active_slot / cols) as f32 * (data.chip_height + 6.0);
                if !chip.retiring {
                    chip.x.step(target_x, dt, reduced, motion_deferred, false);
                    chip.y.step(target_y, dt, reduced, motion_deferred, false);
                    chip.w.step(unit_w, dt, reduced, motion_deferred, false);
                } else {
                    if !chip.x.ready {
                        chip.x.snap(target_x);
                    }
                    if !chip.y.ready {
                        chip.y.snap(target_y);
                    }
                    if !chip.w.ready {
                        chip.w.snap(unit_w);
                    }
                }
            }
            if block_shown {
                for chip in &chips {
                    let key = format!("chip:{}", chip.unit);
                    let active = !chip.retiring;
                    let (shown, level, dep_lift) =
                        self.block_presence(&key, active, now, reduced, FACT_ENTER_DELAY_MS);
                    if !shown {
                        continue;
                    }
                    let slide = (if chip.retiring { 0.0 } else { 6.0 }) * (1.0 - level);
                    let chip_x = content.x + chip.x.value + slide;
                    let chip_y = grid_y + chip.y.value + dep_lift;
                    let chip_w = chip.w.value;
                    let chip_rect = Rect::new(chip_x, chip_y, chip_w, data.chip_height);
                    let transition_alpha = if self.transition_active()
                        && self
                            .notice
                            .as_ref()
                            .is_some_and(|notice| notice.unit == chip.unit)
                    {
                        notice_phase
                    } else {
                        level
                    };
                    let chip_opacity = transition_alpha * block_level * opacity;
                    if chip_opacity <= 0.001 {
                        continue;
                    }
                    let phase =
                        support_phase(&chip.fact.stage, &chip.fact.unit, &chip.fact.direction);
                    let fresh = is_fresh_enough(chip.fact.updated_at, display_time, FACT_EXPIRE);
                    let (fill, border, glyph_ink) = match phase {
                        "on_scene" => (
                            tint_alpha(C_WANTED_RED, if fresh { 0.18 } else { 0.09 }),
                            tint_alpha(C_SUPPORT_ALERT, if fresh { 0.90 } else { 0.50 }),
                            C_SUPPORT_ALERT,
                        ),
                        "incoming" => (
                            Color::rgba(1.0, 1.0, 1.0, 0.06),
                            Color::rgba(1.0, 1.0, 1.0, if fresh { 0.36 } else { 0.20 }),
                            C_INK_SECONDARY,
                        ),
                        _ => (
                            Color::rgba(1.0, 1.0, 1.0, 0.05),
                            plate_stroke,
                            if matches!(phase, "unavailable" | "withdrawn" | "leaving") {
                                C_INK_MUTED
                            } else {
                                C_INK_SECONDARY
                            },
                        ),
                    };
                    let fill_key = format!("chip-fill:{}", chip.unit);
                    let border_key = format!("chip-border:{}", chip.unit);
                    let fill_now = transition_color(
                        &mut self.text_colors,
                        &fill_key,
                        fill,
                        now,
                        reduced,
                        250.0,
                    );
                    let border_now = transition_color(
                        &mut self.text_colors,
                        &border_key,
                        border,
                        now,
                        reduced,
                        250.0,
                    );
                    let revision = format!(
                        "[{}|{}|{}]",
                        stage_label(&chip.fact),
                        chip.fact.stage,
                        chip.fact.updated_at
                    );
                    let mkey = format!("deployment:{}", chip.unit);
                    let (m_level, m_lift, _highlight) =
                        self.fact_motion(&mkey, true, &revision, now, reduced);
                    let content_alpha = chip_opacity * m_level;
                    elements.push(Element::RoundRect {
                        rect: chip_rect,
                        radius: 1.0,
                        fill: Some(fill_now.with_alpha(chip_opacity)),
                        stroke: Some(Stroke {
                            color: border_now.with_alpha(chip_opacity),
                            width: 1.0,
                        }),
                        dash: None,
                    });
                    if let Some(glow_start) = chip.glow_start {
                        let elapsed = now - glow_start;
                        if !reduced && elapsed >= 0.0 && elapsed < 0.22 {
                            let t = (elapsed / 0.22).clamp(0.0, 1.0) as f32;
                            let glow = 1.0 - out_cubic(t);
                            elements.push(Element::RoundRect {
                                rect: chip_rect,
                                radius: 1.0,
                                fill: Some(Color {
                                    r: C_SUPPORT_ALERT.r,
                                    g: C_SUPPORT_ALERT.g,
                                    b: C_SUPPORT_ALERT.b,
                                    a: 0.08 * glow * chip_opacity,
                                }),
                                stroke: Some(Stroke {
                                    color: C_SUPPORT_ALERT.with_alpha(0.35 * glow * chip_opacity),
                                    width: 1.0,
                                }),
                                dash: None,
                            });
                        }
                    }
                    let label = stage_label(&chip.fact);
                    let label_w = metrics.advance(&label, PX_META, Weight::Medium);
                    let max_row = if chip.retiring {
                        (chip_rect.w - 14.0).max(0.0)
                    } else {
                        (unit_w - 14.0).max(0.0)
                    };
                    let content_w = max_row.min(label_w + 19.0).max(0.0);
                    let start_x = chip_rect.x + (chip_rect.w - content_w) * 0.5;
                    let content_y = chip_rect.y + m_lift;
                    let glyph = stage_glyph(&chip.fact);
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(start_x, content_y, 14.0, data.chip_height),
                        text: glyph.to_owned(),
                        size: PX_META,
                        weight: Weight::Medium,
                        color: fade(glyph_ink).with_alpha(content_alpha),
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(chip_rect),
                    }));
                    let label_rect = Rect::new(
                        start_x + 14.0 + 5.0,
                        content_y,
                        (content_w - 19.0).max(0.0),
                        data.chip_height,
                    );
                    let ink = fact_value_ink(chip.fact.updated_at, display_time);
                    elements.push(Element::Text(TextRun {
                        rect: label_rect,
                        text: elide(&label, label_rect.w, metrics, PX_META, Weight::Medium),
                        size: PX_META,
                        weight: Weight::Medium,
                        color: fade(ink).with_alpha(content_alpha),
                        align: Align::Center,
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

fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_break = false;
    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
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

fn ticker_pages(text: &str, width: f32, metrics: &dyn Metrics) -> Vec<String> {
    let width = width.max(1.0);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for ch in text.chars() {
        if !line.is_empty() {
            let mut candidate = line.clone();
            candidate.push(ch);
            if metrics.advance(&candidate, PX_BODY, Weight::Medium) > width {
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

fn reduced_ticker_page(pages: &[String], elapsed: f64) -> usize {
    if pages.len() <= 1 {
        return 0;
    }
    let mut remaining = elapsed.max(0.0);
    let mut index = 0usize;
    loop {
        let duration = (pages[index].chars().count() as f64 * 0.2 + 0.8).max(2.0);
        if remaining < duration {
            return index;
        }
        remaining -= duration;
        index = (index + 1) % pages.len();
    }
}

pub(super) fn draw_header_icon(
    elements: &mut Vec<Element>,
    state: &str,
    x: f32,
    y: f32,
    size: f32,
    color: Color,
) {
    let (w, h) = (size, size);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let line = |points: Vec<(f32, f32)>, width: f32, alpha: f32, closed: bool| Element::Polyline {
        points,
        color,
        width,
        closed,
        alpha,
    };
    match state {
        "reported" => {
            elements.push(line(
                vec![
                    (x + 2.0, y + 3.0),
                    (x + w - 2.0, y + 3.0),
                    (x + w - 2.0, y + h - 3.0),
                    (x + 2.0, y + h - 3.0),
                ],
                1.75,
                1.0,
                true,
            ));
            elements.push(line(
                vec![(x + 5.0, y + 6.0), (x + w - 5.0, y + 6.0)],
                1.75,
                1.0,
                false,
            ));
            elements.push(line(
                vec![(x + 5.0, y + 10.0), (x + w - 7.0, y + 10.0)],
                1.75,
                1.0,
                false,
            ));
        }
        "visual" | "regained" => {
            let mut points = quadratic_points(x + 1.5, cy, cx, y + 2.2, x + w - 1.5, cy, 12);
            points.extend(quadratic_points(
                x + w - 1.5,
                cy,
                cx,
                y + h - 2.2,
                x + 1.5,
                cy,
                12,
            ));
            elements.push(line(points, 1.75, 1.0, false));
            elements.push(Element::Circle {
                cx,
                cy,
                radius: 3.1,
                fill: Some(color),
                stroke: None,
                alpha: 1.0,
                start_angle: 0.0,
                end_angle: std::f32::consts::TAU,
            });
            if state == "regained" {
                elements.push(Element::Circle {
                    cx,
                    cy,
                    radius: 5.4,
                    fill: None,
                    stroke: Some(Stroke { color, width: 1.15 }),
                    alpha: 1.0,
                    start_angle: 0.0,
                    end_angle: std::f32::consts::TAU,
                });
            }
        }
        "lost" => {
            let mut points = quadratic_points(x + 2.0, cy, cx, y + 3.0, x + w - 2.0, cy, 12);
            points.extend(quadratic_points(
                x + w - 2.0,
                cy,
                cx,
                y + h - 3.0,
                x + 2.0,
                cy,
                12,
            ));
            elements.push(line(points, 1.75, 0.72, false));
            elements.push(Element::Circle {
                cx,
                cy,
                radius: 2.3,
                fill: None,
                stroke: Some(Stroke { color, width: 1.75 }),
                alpha: 0.72,
                start_angle: 0.0,
                end_angle: std::f32::consts::TAU,
            });
            elements.push(line(
                vec![(x + 2.5, y + h - 2.5), (x + w - 2.5, y + 2.5)],
                2.0,
                1.0,
                false,
            ));
        }
        "searching" => {
            elements.push(Element::Polyline {
                points: arc_polyline(
                    cx,
                    cy,
                    6.2,
                    -std::f32::consts::PI * 0.75,
                    std::f32::consts::PI * 0.45,
                    16,
                ),
                color,
                width: 1.75,
                closed: false,
                alpha: 1.0,
            });
            elements.push(Element::Polyline {
                points: arc_polyline(
                    cx,
                    cy,
                    6.2,
                    std::f32::consts::PI * 0.65,
                    std::f32::consts::PI * 1.1,
                    12,
                ),
                color,
                width: 1.75,
                closed: false,
                alpha: 0.45,
            });
            elements.push(Element::Circle {
                cx,
                cy,
                radius: 2.0,
                fill: Some(color),
                stroke: None,
                alpha: 1.0,
                start_angle: 0.0,
                end_angle: std::f32::consts::TAU,
            });
        }
        "suspected" => {
            elements.push(line(
                vec![
                    (cx, y + 2.0),
                    (x + w - 2.0, cy),
                    (cx, y + h - 2.0),
                    (x + 2.0, cy),
                ],
                1.75,
                1.0,
                true,
            ));
            elements.push(Element::Circle {
                cx,
                cy,
                radius: 1.8,
                fill: Some(color),
                stroke: None,
                alpha: 1.0,
                start_angle: 0.0,
                end_angle: std::f32::consts::TAU,
            });
        }
        _ => {
            elements.push(line(
                vec![(x + 3.0, cy), (x + w - 3.0, cy)],
                2.2,
                1.0,
                false,
            ));
        }
    }
}

pub(super) fn arc_polyline(
    cx: f32,
    cy: f32,
    radius: f32,
    start: f32,
    end: f32,
    segments: usize,
) -> Vec<(f32, f32)> {
    let mut points = Vec::with_capacity(segments + 1);
    for index in 0..=segments {
        let t = start + (end - start) * index as f32 / segments as f32;
        points.push((cx + radius * t.cos(), cy + radius * t.sin()));
    }
    points
}

fn quadratic_points(
    x0: f32,
    y0: f32,
    cx: f32,
    cy: f32,
    x1: f32,
    y1: f32,
    segments: usize,
) -> Vec<(f32, f32)> {
    let mut points = Vec::with_capacity(segments + 1);
    for index in 0..=segments {
        let t = index as f32 / segments as f32;
        let u = 1.0 - t;
        points.push((
            u * u * x0 + 2.0 * u * t * cx + t * t * x1,
            u * u * y0 + 2.0 * u * t * cy + t * t * y1,
        ));
    }
    points
}

pub(super) fn draw_mobility_glyph(
    elements: &mut Vec<Element>,
    mode_key: &str,
    rect: Rect,
    color: Color,
) {
    let (ox, oy) = (rect.x, rect.y);
    let line = |points: Vec<(f32, f32)>, closed: bool| Element::Polyline {
        points,
        color,
        width: 1.35,
        closed,
        alpha: 1.0,
    };
    match mode_key {
        "foot" => {
            elements.push(Element::Circle {
                cx: ox + 7.0,
                cy: oy + 3.2,
                radius: 1.8,
                fill: Some(color),
                stroke: None,
                alpha: 1.0,
                start_angle: 0.0,
                end_angle: std::f32::consts::TAU,
            });
            elements.push(line(
                vec![
                    (ox + 7.0, oy + 5.4),
                    (ox + 6.2, oy + 9.5),
                    (ox + 4.2, oy + 12.6),
                ],
                false,
            ));
            elements.push(line(
                vec![(ox + 6.5, oy + 9.2), (ox + 9.5, oy + 12.6)],
                false,
            ));
            elements.push(line(
                vec![(ox + 4.5, oy + 7.2), (ox + 9.5, oy + 7.6)],
                false,
            ));
        }
        "boat" => {
            elements.push(line(
                vec![
                    (ox + 2.0, oy + 9.5),
                    (ox + 12.0, oy + 9.5),
                    (ox + 10.4, oy + 12.0),
                    (ox + 3.6, oy + 12.0),
                ],
                true,
            ));
            elements.push(line(
                vec![
                    (ox + 5.0, oy + 9.5),
                    (ox + 6.5, oy + 5.5),
                    (ox + 9.5, oy + 9.5),
                ],
                false,
            ));
        }
        "aircraft" => {
            elements.push(line(
                vec![
                    (ox + 7.0, oy + 1.3),
                    (ox + 8.1, oy + 5.1),
                    (ox + 12.3, oy + 8.5),
                    (ox + 8.1, oy + 7.5),
                    (ox + 7.9, oy + 10.4),
                    (ox + 9.2, oy + 12.0),
                    (ox + 7.0, oy + 11.4),
                    (ox + 4.8, oy + 12.0),
                    (ox + 6.1, oy + 10.4),
                    (ox + 5.9, oy + 7.5),
                    (ox + 1.7, oy + 8.5),
                    (ox + 5.9, oy + 5.1),
                ],
                true,
            ));
        }
        _ => {
            elements.push(line(
                vec![
                    (ox + 2.0, oy + 9.5),
                    (ox + 2.0, oy + 7.2),
                    (ox + 4.2, oy + 4.4),
                    (ox + 9.8, oy + 4.4),
                    (ox + 12.0, oy + 7.2),
                    (ox + 12.0, oy + 9.5),
                ],
                true,
            ));
            for cx in [ox + 4.3, ox + 9.7] {
                elements.push(Element::Circle {
                    cx,
                    cy: oy + 10.6,
                    radius: 1.3,
                    fill: Some(color),
                    stroke: None,
                    alpha: 1.0,
                    start_angle: 0.0,
                    end_angle: std::f32::consts::TAU,
                });
            }
        }
    }
}

pub(super) fn draw_pin_glyph(elements: &mut Vec<Element>, x: f32, y: f32, color: Color) {
    let (ox, oy) = (x, y);
    let mut arc = arc_polyline(
        ox + 7.0,
        oy + 5.5,
        3.3,
        std::f32::consts::PI,
        std::f32::consts::TAU,
        10,
    );
    arc.push((ox + 7.0, oy + 12.2));
    arc.push((ox + 3.7, oy + 5.5));
    elements.push(Element::Polyline {
        points: arc,
        color,
        width: 1.35,
        closed: false,
        alpha: 1.0,
    });
    elements.push(Element::Circle {
        cx: ox + 7.0,
        cy: oy + 5.5,
        radius: 1.15,
        fill: Some(color),
        stroke: None,
        alpha: 1.0,
        start_angle: 0.0,
        end_angle: std::f32::consts::TAU,
    });
}

pub(super) fn draw_shirt_glyph(elements: &mut Vec<Element>, x: f32, y: f32, color: Color) {
    let ox = x + 2.0;
    let mut points = vec![
        (ox + 4.0, y + 2.0),
        (ox + 1.0, y + 5.0),
        (ox + 3.0, y + 7.0),
        (ox + 4.0, y + 6.0),
        (ox + 4.0, y + 12.0),
        (ox + 10.0, y + 12.0),
        (ox + 10.0, y + 6.0),
        (ox + 11.0, y + 7.0),
        (ox + 13.0, y + 5.0),
        (ox + 10.0, y + 2.0),
    ];
    let curve = quadratic_points(ox + 10.0, y + 2.0, ox + 7.0, y + 5.0, ox + 4.0, y + 2.0, 8);
    points.extend(curve.into_iter().skip(1));
    elements.push(Element::Polyline {
        points,
        color,
        width: 1.2,
        closed: false,
        alpha: 1.0,
    });
}
