//! 上游 Veyra 警频字幕条（`PoliceCaptionStack` / `PoliceCaptionPlate` /
//! `DispatchTicker` / `SidePresence`）的完整移植：最多三行、逐行进出场、
//! 说话人徽标、换句过渡、标题/原文滚动与减弱动效分页。

use super::engine::{reveal_height, reveal_width};
use super::model::UpstreamStatus;
use super::scene::{
    Align, Color, Element, InkKind, Metrics, Px, Rect, ShadowTap, Stroke, TextRun, VAlign, Weight,
};
use crate::ui_motion;

/// 上游 `PoliceCaptionStack` 的物理行数上限（`visibleCaptionInputs.slice(0, 3)`）。
pub(crate) const MAX_PLATES: usize = crate::settings::MAX_UPSTREAM_CAPTION_LINES;
const SIDE_ENTER_MS: f64 = 360.0;
const SIDE_EXIT_MS: f64 = 300.0;
const BODY_OUT_MS: f64 = 60.0;
const BODY_IN_ROLE_MS: f64 = 140.0;
const BODY_IN_SAME_MS: f64 = 120.0;
const ROW_GAP: f32 = 8.0;
const HORIZONTAL_PADDING: f32 = 14.0;
const INLINE_GAP: f32 = 8.0;
const CAPTION_CORNER_RADIUS: f32 = 0.0;
const RADIO_ICON_SIZE: f32 = 20.0;
const SPEAKER_GAP: f32 = 6.0;
const SOURCE_GAP: f32 = 3.0;

const C_CAPTION_BG: Color = Color::rgba(5.0 / 255.0, 8.0 / 255.0, 10.0 / 255.0, 0.55);
const C_INK_PRIMARY: Color = Color::rgb(255, 255, 255);
const C_SUBTITLE_TEXT: Color = Color::rgb(245, 245, 245);
const C_PRIMARY_CHINESE: Color = Color::rgb(250, 250, 250);
const C_TEXT2: Color = Color::rgba(1.0, 1.0, 1.0, 0.66);
const C_DISPATCHER: Color = Color::rgb(0xE9, 0xE0, 0xC6);
const C_OFFICER: Color = Color::rgb(0x91, 0xB6, 0xDF);
const C_AIR: Color = Color::rgb(0x96, 0xCE, 0xDB);
const C_MILITARY: Color = Color::rgb(0xAF, 0xC4, 0x9B);

fn radio_text_scale(px: f32) -> f32 {
    if px > 0.0 {
        1.0 - 1.5 / px
    } else {
        1.0
    }
}

/// 缩小后的实际绘制字号：绘制层按 `(size * scale).round()` 取整数像素排字，
/// 量宽也要用同一个整数，否则 24×0.9375=22.5 会按 22.5 量、按 23 画，
/// 行尾约 2% 的字宽被裁掉（短句不滚动、最后半个字看不到）。
fn radio_drawn_size(px: f32) -> f32 {
    (px * radio_text_scale(px)).round().max(1.0)
}

fn has_kana(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch as u32, 0x3041..=0x3096 | 0x30a1..=0x30fa | 0xff66..=0xff9d))
}

fn has_hangul(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(ch as u32, 0x1100..=0x11ff | 0x3130..=0x318f | 0xa960..=0xa97f | 0xac00..=0xd7ff)
    })
}

fn is_chinese_caption(text: &str) -> bool {
    has_cjk(text) && !has_kana(text) && !has_hangul(text)
}

fn speaker_label(role: &str) -> &'static str {
    match role {
        "dispatcher" => "调度中心",
        "officer" => "警员",
        "air_dispatch" => "空中支援",
        "military" => "军方",
        "air_unit" => "空中单位",
        _ => "警频",
    }
}

fn speaker_icon(role: &str) -> &'static str {
    match role {
        "dispatcher" => "speaker-dispatcher",
        "officer" => "speaker-officer",
        "air_dispatch" => "speaker-air",
        "military" => "speaker-military",
        "air_unit" => "speaker-air-unit",
        _ => "speaker-radio",
    }
}

fn channel_ink(role: &str) -> Color {
    match role {
        "dispatcher" => C_DISPATCHER,
        "military" => C_MILITARY,
        "air_dispatch" | "air_unit" => C_AIR,
        _ => C_OFFICER,
    }
}

fn primary_ink(text: &str) -> Color {
    if is_chinese_caption(text) {
        C_PRIMARY_CHINESE
    } else {
        C_SUBTITLE_TEXT
    }
}

fn source_weight(text: &str) -> Weight {
    if is_chinese_caption(text) {
        Weight::Medium
    } else {
        Weight::Regular
    }
}

fn source_ink(text: &str) -> Color {
    if is_chinese_caption(text) {
        Color::rgb(0xFA, 0xFA, 0xFA)
    } else {
        Color::rgba(1.0, 1.0, 1.0, 0.55)
    }
}

/// 上游 `captionFont`：含中日韩统一表意文字时用中文字体（1.448em 行高），
/// 否则用 Roboto Condensed（1.171875em 行高）。
pub(crate) fn has_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x1100..=0x11ff
                | 0x3130..=0x318f
                | 0x3400..=0x9fff
                | 0xa960..=0xa97f
                | 0xac00..=0xd7ff
                | 0xf900..=0xfaff
                | 0x20000..=0x323af
        )
    })
}

/// 一条进入上游警频字幕条的输入。`identity` 只标识「这一句/这一次播报」，
/// 正文修订不会换行；`text` 是已经按显示模式选好的主文。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CaptionItem {
    pub identity: String,
    pub audio_id: String,
    pub text: String,
    pub source_text: String,
    /// "dispatcher" / "officer" / "air_dispatch" / "air_unit" / "military" / ""
    pub role: &'static str,
    pub show_english: bool,
    /// 这句播报的时间（上游 `caption.updatedAt`，这里取音频时钟的句首），
    /// 用来和目视事实的时间比较、按新到旧排序。
    pub timestamp: f64,
}

pub(crate) struct CaptionFrame {
    pub visible: bool,
    pub elements: Vec<Element>,
    pub bounds: Rect,
}

#[derive(Clone, Debug, Default)]
struct Snapshot {
    text: String,
    role: &'static str,
    label: &'static str,
    source_text: String,
    show_english: bool,
    key: String,
}

#[derive(Clone, Copy, Debug)]
struct Limits {
    min_width: f32,
    max_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    In,
    Out,
}

#[derive(Clone, Copy, Debug)]
struct Tween {
    start: f64,
    from: f32,
    to: f32,
    duration: f64,
}

impl Tween {
    fn progress(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return 1.0;
        }
        ((now - self.start) / self.duration).clamp(0.0, 1.0) as f32
    }

    fn linear(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * self.progress(now)
    }

    fn out_cubic(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return self.to;
        }
        self.from + (self.to - self.from) * out_cubic(self.progress(now))
    }

    fn done(&self, now: f64) -> bool {
        now >= self.start + self.duration
    }
}

fn out_cubic(t: f32) -> f32 {
    ui_motion::ease_out_cubic(t)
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

#[derive(Clone, Copy, Debug, Default)]
struct Presence {
    active: bool,
    shown: bool,
    progress: f32,
    motion: Option<Tween>,
    entering: bool,
    exiting: bool,
    retired: bool,
}

impl Presence {
    fn refresh(&mut self, active: bool, now: f64, reduced: bool) {
        self.retired = false;
        if reduced {
            if self.shown && !active {
                self.retired = true;
            }
            self.active = active;
            self.shown = active;
            self.progress = if active { 1.0 } else { 0.0 };
            self.motion = None;
            self.entering = false;
            self.exiting = false;
            return;
        }
        let was_active = self.active;
        self.active = active;
        if active {
            if !self.shown {
                self.shown = true;
                self.progress = 0.0;
                self.motion = Some(Tween {
                    start: now,
                    from: 0.0,
                    to: 1.0,
                    duration: SIDE_ENTER_MS / 1000.0,
                });
            } else if self.motion.is_some_and(|motion| motion.to < 1.0) {
                // 退场途中重新激活：停掉退场，从当前进度倒回进入。
                if let Some(motion) = self.motion {
                    self.progress = motion.linear(now).clamp(0.0, 1.0);
                }
                self.motion = (self.progress < 1.0).then(|| Tween {
                    start: now,
                    from: self.progress,
                    to: 1.0,
                    duration: (SIDE_ENTER_MS * f64::from(1.0 - self.progress)) / 1000.0,
                });
            } else if !was_active || (self.motion.is_none() && self.progress < 1.0) {
                // 上游 refresh 会先停掉当前动画，再按剩余进度重开进入动画。
                self.motion = Some(Tween {
                    start: now,
                    from: self.progress,
                    to: 1.0,
                    duration: (SIDE_ENTER_MS * f64::from(1.0 - self.progress)) / 1000.0,
                });
            }
        } else if self.shown {
            if was_active || self.motion.is_none() {
                self.motion = Some(Tween {
                    start: now,
                    from: self.progress,
                    to: 0.0,
                    duration: (SIDE_EXIT_MS * f64::from(self.progress)) / 1000.0,
                });
            }
        } else {
            self.motion = None;
            self.retired = true;
        }
    }

    fn step(&mut self, now: f64) {
        if let Some(motion) = self.motion {
            // 上游 SidePresence 是 Linear 进度，展开缓动在 reveal_width/height。
            self.progress = motion.linear(now).clamp(0.0, 1.0);
            if motion.done(now) {
                self.motion = None;
                if motion.to >= 1.0 {
                    self.progress = 1.0;
                } else {
                    self.progress = 0.0;
                    if !self.active {
                        self.shown = false;
                        self.retired = true;
                    }
                }
            }
        }
        self.entering = self.shown && self.active && self.progress < 1.0;
        self.exiting = self.shown && !self.active;
    }

    fn dismiss(&mut self) {
        self.active = false;
        self.shown = false;
        self.progress = 0.0;
        self.motion = None;
        self.entering = false;
        self.exiting = false;
        self.retired = true;
    }
}

#[derive(Clone, Debug)]
struct ChannelTone {
    value: Color,
    from: Color,
    to: Color,
    start: f64,
    animating: bool,
}

impl Default for ChannelTone {
    fn default() -> Self {
        Self {
            value: C_OFFICER,
            from: C_OFFICER,
            to: C_OFFICER,
            start: 0.0,
            animating: false,
        }
    }
}

impl ChannelTone {
    fn set_target(&mut self, target: Color, now: f64, reduced: bool) {
        if self.to == target {
            return;
        }
        self.to = target;
        if reduced {
            self.value = target;
            self.from = target;
            self.animating = false;
        } else {
            self.from = self.value;
            self.start = now;
            self.animating = true;
        }
    }

    fn snap(&mut self, target: Color) {
        self.value = target;
        self.from = target;
        self.to = target;
        self.animating = false;
    }

    fn step(&mut self, now: f64, reduced: bool) {
        if reduced {
            self.value = self.to;
            self.animating = false;
            return;
        }
        if !self.animating {
            return;
        }
        let t = ((now - self.start) / 0.14).clamp(0.0, 1.0) as f32;
        // 上游 ColorAnimation 默认 Linear。
        self.value = self.from.mix(self.to, t);
        if t >= 1.0 {
            self.value = self.to;
            self.animating = false;
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Ticker {
    primed: bool,
    single_line: String,
    width: f32,
    overflow: f32,
    reset_key: String,
    running: bool,
    visible: bool,
    layout_settled: bool,
    reduced: bool,
    scrolling: bool,
    scroll_start: f64,
    scroll_duration: f64,
    offset: f32,
    pages: Vec<String>,
    page_index: usize,
    page_since: f64,
}

struct TickerInput<'a> {
    text: &'a str,
    width: f32,
    size: f32,
    weight: Weight,
    visible: bool,
    running: bool,
    layout_settled: bool,
    reduced: bool,
    reset_key: &'a str,
    reading_len: usize,
    scale: f32,
}

struct TickerDraw {
    text: String,
    x_offset: f32,
    /// 循环回到开头时用短淡入淡出遮住跳变，避免文字瞬间跳回起点。
    fade: f32,
}

impl Ticker {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn prepare(&mut self, now: f64, input: TickerInput<'_>, metrics: &dyn Metrics) -> TickerDraw {
        let line = single_line(input.text);
        let drawn = (input.size * input.scale).round().max(1.0);
        let advance = metrics.advance(&line, drawn, input.weight);
        let overflow = (advance.ceil() - input.width).max(0.0);
        let reading = (2.5 + input.reading_len as f32 / 4.0).clamp(4.0, 60.0);
        let pps = 42.0_f32.max(overflow / (reading - 3.2).max(1.0));
        let pages = if input.reduced {
            ticker_pages(
                &line,
                input.width,
                input.size,
                input.weight,
                input.scale,
                metrics,
            )
        } else {
            vec![line.clone()]
        };

        let primed = self.primed;
        let text_changed = self.single_line != line;
        let reset_changed = self.reset_key != input.reset_key;
        let overflow_changed = (self.overflow - overflow).abs() > 0.001;
        let motion_changed = self.reduced != input.reduced;
        let running_changed = self.running != input.running;
        let visible_changed = self.visible != input.visible;
        let layout_changed = self.layout_settled != input.layout_settled;

        self.primed = true;
        self.single_line = line;
        self.width = input.width;
        self.overflow = overflow;
        self.reset_key = input.reset_key.to_owned();
        self.running = input.running;
        self.visible = input.visible;
        self.layout_settled = input.layout_settled;
        self.reduced = input.reduced;
        self.pages = pages;

        let restarted = !primed
            || text_changed
            || reset_changed
            || overflow_changed
            || motion_changed
            || visible_changed
            || layout_changed
            || (running_changed && input.running);
        if running_changed && !input.running {
            self.scrolling = false;
        }
        if restarted {
            self.offset = 0.0;
            self.page_index = 0;
            self.page_since = now;
            self.scrolling = false;
            if input.running
                && input.visible
                && !input.reduced
                && input.layout_settled
                && overflow > 0.0
            {
                let duration_ms = (overflow / pps * 1000.0).ceil().max(1.0);
                self.scroll_start = now;
                self.scroll_duration = duration_ms as f64 / 1000.0;
                self.scrolling = true;
            }
        }

        let mut fade = 1.0_f32;
        if self.scrolling && !input.reduced {
            let elapsed = (now - self.scroll_start).max(0.0);
            let cycle = 1.2 + self.scroll_duration + 1.8;
            let t = if cycle > 0.0 { elapsed % cycle } else { 0.0 };
            if t < 1.2 {
                self.offset = 0.0;
                if elapsed > t + 1e-9 {
                    // 第二轮循环从起点淡入，第一轮开头直接显示。
                    fade = ui_motion::smoothstep((t / 0.25) as f32);
                }
            } else if t < 1.2 + self.scroll_duration {
                self.offset = (((t - 1.2) / self.scroll_duration) as f32 * self.overflow)
                    .clamp(0.0, self.overflow);
            } else {
                self.offset = self.overflow;
                fade = ui_motion::smoothstep(((cycle - t) / 0.25) as f32);
            }
        }

        if input.reduced && input.running && input.visible && self.pages.len() > 1 {
            loop {
                let index = self.page_index.min(self.pages.len() - 1);
                let chars = self.pages[index].encode_utf16().count() as f64;
                let interval = (chars * 200.0 + 800.0).max(2000.0) / 1000.0;
                if now >= self.page_since + interval {
                    self.page_index = (self.page_index + 1) % self.pages.len();
                    self.page_since += interval;
                } else {
                    break;
                }
            }
        }

        let x_offset = if overflow > 0.0 { -self.offset } else { 0.0 };
        let text = if input.reduced {
            let index = self.page_index.min(self.pages.len().saturating_sub(1));
            self.pages.get(index).cloned().unwrap_or_default()
        } else {
            self.single_line.clone()
        };
        TickerDraw {
            text,
            x_offset,
            fade,
        }
    }
}

fn ticker_pages(
    text: &str,
    width: f32,
    size: f32,
    weight: Weight,
    scale: f32,
    metrics: &dyn Metrics,
) -> Vec<String> {
    let width = width.max(1.0);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let drawn = (size * scale).round().max(1.0);
    for ch in text.chars() {
        if !line.is_empty() {
            let mut candidate = line.clone();
            candidate.push(ch);
            if metrics.advance(&candidate, drawn, weight) > width {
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

fn speaker_width(label: &str, metrics: &dyn Metrics) -> f32 {
    if label.is_empty() {
        0.0
    } else {
        let size = metrics.px(Px::Label);
        metrics
            .advance(&format!("{label}:"), radio_drawn_size(size), Weight::Medium)
            .ceil()
            + RADIO_ICON_SIZE
            + SPEAKER_GAP
    }
}

struct Plate {
    assigned_key: String,
    input: Option<CaptionItem>,
    presence: Presence,
    active_prev: bool,
    presented: Snapshot,
    pending: Option<Snapshot>,
    switch_phase: Phase,
    fade_started_at: f64,
    enter_ms: f64,
    body_level: f32,
    body_shift_x: f32,
    badge_level: f32,
    badge_shift_y: f32,
    channel_pulse: f32,
    icon_pulse: f32,
    dim_opacity: f32,
    dim_from: f32,
    dim_to: f32,
    dim_start: Option<f64>,
    layout_width: f32,
    frame_width: f32,
    frame_height: f32,
    frame_width_target: f32,
    frame_height_target: f32,
    instant_size: bool,
    body_out: Option<Tween>,
    body_in: Option<(Tween, Tween)>,
    badge_out: Option<Tween>,
    badge_in: Option<(Tween, Tween)>,
    channel_flash: Option<Tween>,
    icon_flash: Option<Tween>,
    width_morph: Option<Tween>,
    height_morph: Option<Tween>,
    tone: ChannelTone,
    ticker_primary: Ticker,
    ticker_source: Ticker,
}

impl Default for Plate {
    fn default() -> Self {
        Self {
            assigned_key: String::new(),
            input: None,
            presence: Presence::default(),
            active_prev: false,
            presented: Snapshot::default(),
            pending: None,
            switch_phase: Phase::Idle,
            fade_started_at: 0.0,
            enter_ms: BODY_IN_SAME_MS,
            body_level: 1.0,
            body_shift_x: 0.0,
            badge_level: 1.0,
            badge_shift_y: 0.0,
            channel_pulse: 0.0,
            icon_pulse: 0.0,
            dim_opacity: 1.0,
            dim_from: 1.0,
            dim_to: 1.0,
            dim_start: None,
            layout_width: 300.0,
            frame_width: 300.0,
            frame_height: 32.0,
            frame_width_target: 300.0,
            frame_height_target: 32.0,
            instant_size: true,
            body_out: None,
            body_in: None,
            badge_out: None,
            badge_in: None,
            channel_flash: None,
            icon_flash: None,
            width_morph: None,
            height_morph: None,
            tone: ChannelTone::default(),
            ticker_primary: Ticker::default(),
            ticker_source: Ticker::default(),
        }
    }
}

fn slot_key(item: &CaptionItem) -> String {
    let base = if !item.identity.is_empty() {
        item.identity.as_str()
    } else if !item.audio_id.is_empty() {
        item.audio_id.as_str()
    } else {
        item.text.as_str()
    };
    format!("{base}\u{1f}{}", item.audio_id)
}

impl Plate {
    fn snapshot(&self, item: &CaptionItem) -> Snapshot {
        let role = item.role;
        let text = item.text.clone();
        let source_text = item.source_text.clone();
        let show_english = item.show_english && !source_text.is_empty();
        let identity = slot_key(item);
        let key =
            format!("{identity}\u{1e}{text}\u{1e}{role}\u{1e}{source_text}\u{1e}{show_english}");
        Snapshot {
            text,
            role,
            label: speaker_label(role),
            source_text,
            show_english,
            key,
        }
    }

    fn source_visible(&self) -> bool {
        self.presented.show_english && !self.presented.source_text.is_empty()
    }

    fn body_height(&self, metrics: &dyn Metrics) -> f32 {
        let primary_text = single_line(&self.presented.text);
        let primary_size = metrics.px(Px::Caption);
        let mut height = (metrics.line_height_for(&primary_text, primary_size, Weight::Medium)
            * radio_text_scale(primary_size))
        .ceil();
        if self.source_visible() {
            let source_text = single_line(&self.presented.source_text);
            let source_size = metrics.px(Px::Source);
            let source = (metrics.source_line_height(
                &source_text,
                source_size,
                source_weight(&source_text),
            ) * radio_text_scale(source_size))
            .ceil();
            height += SOURCE_GAP + source;
        }
        height
    }

    fn row_implicit_height(&self, metrics: &dyn Metrics) -> f32 {
        RADIO_ICON_SIZE.max(self.body_height(metrics))
    }

    fn measure_width(&self, value: &Snapshot, limits: Limits, metrics: &dyn Metrics) -> f32 {
        let lead = if value.text.is_empty() {
            0.0
        } else {
            speaker_width(value.label, metrics)
        };
        let primary_size = metrics.px(Px::Caption);
        let primary =
            metrics.advance(&single_line(&value.text), radio_drawn_size(primary_size), Weight::Medium);
        let source = if value.show_english && !value.source_text.is_empty() {
            let source_text = single_line(&value.source_text);
            let source_size = metrics.px(Px::Source);
            metrics.advance(&source_text, radio_drawn_size(source_size), source_weight(&source_text))
        } else {
            0.0
        };
        (primary.max(source)
            + if lead > 0.0 { lead + INLINE_GAP } else { 0.0 }
            + 2.0 * HORIZONTAL_PADDING)
            .max(limits.min_width)
            .min(limits.max_width)
            .ceil()
    }

    fn stop_content_motion(&mut self) {
        self.body_out = None;
        self.body_in = None;
        self.badge_out = None;
        self.badge_in = None;
        self.channel_flash = None;
        self.icon_flash = None;
    }

    fn clear_presentation(&mut self) {
        self.stop_content_motion();
        self.width_morph = None;
        self.height_morph = None;
        self.pending = None;
        self.switch_phase = Phase::Idle;
        self.body_level = 1.0;
        self.body_shift_x = 0.0;
        self.badge_level = 1.0;
        self.badge_shift_y = 0.0;
        self.channel_pulse = 0.0;
        self.icon_pulse = 0.0;
        self.dim_opacity = 1.0;
        self.dim_from = 1.0;
        self.dim_to = 1.0;
        self.dim_start = None;
        self.presented = Snapshot::default();
        self.ticker_primary.reset();
        self.ticker_source.reset();
        self.tone.snap(C_OFFICER);
    }

    fn drop_plate(&mut self) {
        self.input = None;
        self.assigned_key.clear();
        self.presence.dismiss();
        self.active_prev = false;
        self.clear_presentation();
    }

    fn resize_frame(&mut self, now: f64, reduced: bool, limits: Limits, metrics: &dyn Metrics) {
        if !self.input.is_some() || self.switch_phase == Phase::Out {
            return;
        }
        let width = self.measure_width(&self.presented, limits, metrics);
        let height = (self.row_implicit_height(metrics) + 16.0).ceil();
        if reduced || self.instant_size {
            self.width_morph = None;
            self.height_morph = None;
            self.frame_width_target = width;
            self.frame_height_target = height;
            self.frame_width = width;
            self.frame_height = height;
            return;
        }
        if (self.frame_width_target - width).abs() > 0.0001
            || (self.width_morph.is_none() && (self.frame_width - width).abs() > 0.01)
        {
            self.width_morph = Some(Tween {
                start: now,
                from: self.frame_width,
                to: width,
                duration: self.enter_ms / 1000.0,
            });
            self.frame_width_target = width;
        }
        if (self.frame_height_target - height).abs() > 0.0001
            || (self.height_morph.is_none() && (self.frame_height - height).abs() > 0.01)
        {
            self.height_morph = Some(Tween {
                start: now,
                from: self.frame_height,
                to: height,
                duration: self.enter_ms / 1000.0,
            });
            self.frame_height_target = height;
        }
    }

    fn fit_width(&mut self, now: f64, reduced: bool, limits: Limits, metrics: &dyn Metrics) {
        if self.input.is_none() || self.presented.text.is_empty() {
            return;
        }
        self.layout_width = self
            .measure_width(&self.presented, limits, metrics)
            .max(limits.min_width);
        self.resize_frame(now, reduced, limits, metrics);
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        &mut self,
        value: Snapshot,
        animate: bool,
        changed_role: bool,
        now: f64,
        reduced: bool,
        limits: Limits,
        metrics: &dyn Metrics,
    ) {
        self.badge_out = None;
        let new_width = self.measure_width(&value, limits, metrics);
        self.presented = value;
        self.pending = None;
        self.layout_width = new_width.max(limits.min_width);
        self.enter_ms = if changed_role {
            BODY_IN_ROLE_MS
        } else {
            BODY_IN_SAME_MS
        };
        self.instant_size = !animate;
        self.switch_phase = if animate { Phase::In } else { Phase::Idle };
        self.tone
            .set_target(channel_ink(self.presented.role), now, reduced);
        if animate {
            self.body_level = 0.0;
            self.body_shift_x = if changed_role { -6.0 } else { -4.0 };
            let duration = self.enter_ms / 1000.0;
            self.body_in = Some((
                Tween {
                    start: now,
                    from: 0.0,
                    to: 1.0,
                    duration,
                },
                Tween {
                    start: now,
                    from: self.body_shift_x,
                    to: 0.0,
                    duration,
                },
            ));
            if changed_role {
                self.badge_in = None;
                self.badge_level = 0.0;
                self.badge_shift_y = 5.0;
                self.badge_in = Some((
                    Tween {
                        start: now,
                        from: 0.0,
                        to: 1.0,
                        duration: 0.14,
                    },
                    Tween {
                        start: now,
                        from: 5.0,
                        to: 0.0,
                        duration: 0.14,
                    },
                ));
                self.channel_flash = Some(Tween {
                    start: now,
                    from: 1.0,
                    to: 0.0,
                    duration: 0.14,
                });
            }
            self.icon_flash = Some(Tween {
                start: now,
                from: 1.0,
                to: 0.0,
                duration: 0.14,
            });
        } else {
            self.stop_content_motion();
            self.body_level = 1.0;
            self.body_shift_x = 0.0;
            self.badge_level = 1.0;
            self.badge_shift_y = 0.0;
            self.channel_pulse = 0.0;
            self.icon_pulse = 0.0;
        }
        self.resize_frame(now, reduced, limits, metrics);
    }

    fn commit_pending(&mut self, now: f64, reduced: bool, limits: Limits, metrics: &dyn Metrics) {
        if self.input.is_none() {
            return;
        }
        let Some(pending) = self.pending.clone() else {
            return;
        };
        let changed_role = pending.role != self.presented.role;
        self.settle(
            pending,
            !reduced,
            changed_role,
            now,
            reduced,
            limits,
            metrics,
        );
    }

    fn receive_caption(
        &mut self,
        item: &CaptionItem,
        now: f64,
        reduced: bool,
        limits: Limits,
        metrics: &dyn Metrics,
    ) {
        if self.input.is_none() {
            return;
        }
        let value = self.snapshot(item);
        if value.key == self.presented.key {
            if self.switch_phase == Phase::Out {
                self.stop_content_motion();
                self.pending = None;
                self.switch_phase = Phase::Idle;
                self.body_level = 1.0;
                self.body_shift_x = 0.0;
                self.badge_level = 1.0;
                self.badge_shift_y = 0.0;
                self.resize_frame(now, reduced, limits, metrics);
            }
            return;
        }
        if reduced || self.presented.text.is_empty() {
            let changed_role = value.role != self.presented.role;
            self.settle(value, false, changed_role, now, reduced, limits, metrics);
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key == value.key)
        {
            return;
        }
        let changed_role = value.role != self.presented.role;
        self.pending = Some(value);
        if self.switch_phase != Phase::Out {
            self.body_in = None;
            self.body_out = None;
            self.width_morph = None;
            self.height_morph = None;
            self.switch_phase = Phase::Out;
            self.fade_started_at = now;
            self.body_out = Some(Tween {
                start: now,
                from: self.body_level,
                to: 0.0,
                duration: BODY_OUT_MS / 1000.0,
            });
        }
        if changed_role && self.badge_out.is_none() {
            self.badge_in = None;
            let elapsed_ms = ((now - self.fade_started_at) * 1000.0).max(0.0);
            let duration_ms = (60.0 - elapsed_ms).max(1.0);
            self.badge_out = Some(Tween {
                start: now,
                from: self.badge_level,
                to: 0.0,
                duration: duration_ms / 1000.0,
            });
        }
        if !changed_role && self.badge_out.is_some() {
            self.badge_out = None;
            self.badge_level = 1.0;
            self.badge_shift_y = 0.0;
        }
    }

    fn finish_now(&mut self, now: f64, limits: Limits, metrics: &dyn Metrics) {
        let Some(item) = self.input.clone() else {
            self.clear_presentation();
            return;
        };
        let value = self.snapshot(&item);
        if value.key != self.presented.key {
            let changed_role = value.role != self.presented.role;
            self.settle(value, false, changed_role, now, true, limits, metrics);
            return;
        }
        self.stop_content_motion();
        self.pending = None;
        self.switch_phase = Phase::Idle;
        self.body_level = 1.0;
        self.body_shift_x = 0.0;
        self.badge_level = 1.0;
        self.badge_shift_y = 0.0;
        self.channel_pulse = 0.0;
        self.icon_pulse = 0.0;
        self.instant_size = true;
        self.width_morph = None;
        self.height_morph = None;
        self.tone.snap(channel_ink(self.presented.role));
        self.resize_frame(now, true, limits, metrics);
    }

    fn step(&mut self, now: f64, reduced: bool, limits: Limits, metrics: &dyn Metrics) {
        self.tone.step(now, reduced);
        if reduced {
            return;
        }
        if let Some(tween) = self.body_out {
            self.body_level = tween.linear(now);
            if tween.done(now) {
                self.body_out = None;
                self.commit_pending(now, reduced, limits, metrics);
            }
        }
        if let Some((level, shift)) = self.body_in {
            self.body_level = level.out_cubic(now);
            self.body_shift_x = shift.out_cubic(now);
            if level.done(now) {
                self.body_in = None;
                self.body_level = 1.0;
                self.body_shift_x = 0.0;
                if self.switch_phase == Phase::In {
                    self.switch_phase = Phase::Idle;
                }
            }
        }
        if let Some(tween) = self.badge_out {
            self.badge_level = tween.linear(now);
            if tween.done(now) {
                self.badge_out = None;
            }
        }
        if let Some((level, shift)) = self.badge_in {
            self.badge_level = level.out_cubic(now);
            self.badge_shift_y = shift.out_cubic(now);
            if level.done(now) {
                self.badge_in = None;
                self.badge_level = 1.0;
                self.badge_shift_y = 0.0;
            }
        }
        if let Some(tween) = self.channel_flash {
            self.channel_pulse = tween.out_cubic(now);
            if tween.done(now) {
                self.channel_flash = None;
                self.channel_pulse = 0.0;
            }
        }
        if let Some(tween) = self.icon_flash {
            self.icon_pulse = tween.out_cubic(now);
            if tween.done(now) {
                self.icon_flash = None;
                self.icon_pulse = 0.0;
            }
        }
        if let Some(tween) = self.width_morph {
            self.frame_width = tween.out_cubic(now);
            if tween.done(now) {
                self.frame_width = tween.to;
                self.width_morph = None;
            }
        }
        if let Some(tween) = self.height_morph {
            self.frame_height = tween.out_cubic(now);
            if tween.done(now) {
                self.frame_height = tween.to;
                self.height_morph = None;
            }
        }
    }

    fn layout_settled(&self) -> bool {
        self.width_morph.is_none() && self.height_morph.is_none()
    }

    fn row_space(&self) -> f32 {
        if self.presence.shown {
            reveal_height(self.frame_height.ceil(), self.presence.progress)
        } else {
            0.0
        }
    }

    fn row_gap(&self) -> f32 {
        if self.presence.shown {
            ROW_GAP * (self.presence.progress / 0.36).min(1.0)
        } else {
            0.0
        }
    }

    fn plate_width(&self, limits: Limits) -> f32 {
        self.frame_width.max(limits.min_width).min(limits.max_width)
    }
}

#[derive(Default)]
pub(crate) struct CaptionEngine {
    slots: [Plate; MAX_PLATES],
    ordered: Vec<usize>,
    limits: Option<Limits>,
    newest_key: String,
    /// 常驻的绘制指令缓冲：每帧 clear 后复用容量，避免每帧重新分配 Vec。
    elements_spare: Vec<Element>,
}

impl CaptionEngine {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// 取常驻的绘制指令缓冲：保留容量，只清空上一帧的内容。
    fn take_elements(&mut self) -> Vec<Element> {
        let mut elements = std::mem::take(&mut self.elements_spare);
        elements.clear();
        elements
    }

    /// 把调用方用过的绘制指令缓冲还回引擎，下一帧直接复用它的容量。
    pub(crate) fn recycle_elements(&mut self, mut elements: Vec<Element>) {
        elements.clear();
        if elements.capacity() >= self.elements_spare.capacity() {
            self.elements_spare = elements;
        }
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.slots.iter().any(|slot| slot.presence.shown)
    }

    /// 全部行完全展开后的最大堆叠高度（设计像素）。
    /// 覆盖层用它固定字幕窗口高度，进场时只做可见区裁切而不逐帧改窗口大小。
    pub(crate) fn capacity_height(&self) -> f32 {
        let rows: f32 = self
            .slots
            .iter()
            .map(|slot| slot.frame_height.max(slot.frame_height_target))
            .sum();
        rows + ROW_GAP * (MAX_PLATES.saturating_sub(1)) as f32
    }

    fn sync(&mut self, items: &[CaptionItem], now: f64, reduced: bool) {
        // 上游 visibleCaptionInputs 先截取最新三条；随后反转，自下而上堆叠
        // （最新句在底部）。
        let items = if items.len() > MAX_PLATES {
            &items[..MAX_PLATES]
        } else {
            items
        };
        let incoming: Vec<CaptionItem> = items.iter().rev().cloned().collect();
        let items: &[CaptionItem] = &incoming;
        let keys: Vec<String> = items.iter().map(slot_key).collect();
        self.newest_key = keys.last().cloned().unwrap_or_default();
        for slot in self.slots.iter_mut() {
            let index = if slot.assigned_key.is_empty() {
                None
            } else {
                keys.iter().position(|key| *key == slot.assigned_key)
            };
            slot.input = index.map(|i| items[i].clone());
            if index.is_none() && !slot.presence.shown {
                slot.assigned_key.clear();
            }
        }
        let mut next: Vec<usize> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let mut found = (0..MAX_PLATES).find(|&s| self.slots[s].assigned_key == *key);
            if found.is_none() {
                found = (0..MAX_PLATES).find(|&s| {
                    !self.slots[s].presence.shown && self.slots[s].assigned_key.is_empty()
                });
                if found.is_none() {
                    found = self
                        .ordered
                        .iter()
                        .rev()
                        .find(|&&s| self.slots[s].input.is_none())
                        .copied();
                    if let Some(slot) = found {
                        self.slots[slot].drop_plate();
                    }
                }
                if let Some(slot) = found {
                    self.slots[slot].assigned_key = key.clone();
                    self.slots[slot].input = Some(items[i].clone());
                }
            }
            if let Some(slot) = found {
                if !next.contains(&slot) {
                    next.push(slot);
                }
            }
        }
        let old_ordered = self.ordered.clone();
        for (i, slot) in old_ordered.into_iter().enumerate() {
            if self.slots[slot].presence.shown && self.slots[slot].input.is_none() {
                let at = i.min(next.len());
                if !next.contains(&slot) {
                    next.insert(at, slot);
                }
            }
        }
        self.ordered = next;
        let _ = (now, reduced);
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        now: f64,
        reduced: bool,
        align_right: bool,
        limits: Limits,
        metrics: &dyn Metrics,
    ) -> CaptionFrame {
        let shown: Vec<usize> = self
            .ordered
            .iter()
            .copied()
            .filter(|&slot| self.slots[slot].presence.shown)
            .collect();
        if shown.is_empty() {
            return CaptionFrame {
                visible: false,
                elements: Vec::new(),
                bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
            };
        }
        let stack_width = shown
            .iter()
            .map(|&slot| self.slots[slot].plate_width(limits))
            .fold(limits.min_width, f32::max);
        let mut stack_height = 0.0_f32;
        for (i, &slot) in shown.iter().enumerate() {
            stack_height += self.slots[slot].row_space();
            if i + 1 < shown.len() {
                stack_height += self.slots[slot].row_gap();
            }
        }
        let newest_key = self.newest_key.clone();
        let mut elements = self.take_elements();

        for &slot_index in &self.ordered {
            let row_y: f32 = self
                .ordered
                .iter()
                .take_while(|&&other| other != slot_index)
                .filter(|&&other| self.slots[other].presence.shown)
                .map(|&other| self.slots[other].row_space() + self.slots[other].row_gap())
                .sum();
            let slot = &mut self.slots[slot_index];
            if !slot.presence.shown {
                continue;
            }
            // Previous lines (not the newest) dim the whole plate to 0.5.
            // 上游 `Behavior on opacity { NumberAnimation { duration: 160 } }`。
            let dim_target = if !slot.assigned_key.is_empty() && slot.assigned_key != newest_key {
                0.5
            } else {
                1.0
            };
            if reduced {
                slot.dim_opacity = dim_target;
                slot.dim_from = dim_target;
                slot.dim_to = dim_target;
                slot.dim_start = None;
            } else {
                if (slot.dim_to - dim_target).abs() > 0.0001 {
                    slot.dim_from = slot.dim_opacity;
                    slot.dim_to = dim_target;
                    slot.dim_start = Some(now);
                }
                if let Some(start) = slot.dim_start {
                    let progress = ((now - start) / 0.16).clamp(0.0, 1.0) as f32;
                    slot.dim_opacity = slot.dim_from + (slot.dim_to - slot.dim_from) * progress;
                    if progress >= 1.0 {
                        slot.dim_opacity = slot.dim_to;
                        slot.dim_start = None;
                    }
                }
            }
            let plate_opacity = slot.dim_opacity;
            let row_space = slot.row_space();
            let plate_width = slot.plate_width(limits);
            let plate_x = if align_right {
                stack_width - plate_width
            } else {
                0.0
            };
            let bg_width = reveal_width(plate_width, slot.presence.progress);
            let bg_rect = Rect::new(
                if align_right {
                    plate_x + plate_width - bg_width
                } else {
                    plate_x
                },
                row_y,
                bg_width,
                row_space,
            );
            elements.push(Element::RoundRect {
                rect: bg_rect,
                radius: CAPTION_CORNER_RADIUS,
                fill: Some(C_CAPTION_BG.with_alpha(plate_opacity)),
                stroke: None,
                dash: None,
            });
            elements.push(Element::PushClip(bg_rect));

            let presented = slot.presented.clone();
            if !presented.text.is_empty() || !presented.source_text.is_empty() {
                let layout_width = slot.layout_width;
                let row_x = plate_x + HORIZONTAL_PADDING;
                let row_width = (layout_width - 2.0 * HORIZONTAL_PADDING).max(0.0);
                let primary_text = single_line(&presented.text);
                let primary_size = metrics.px(Px::Caption);
                let primary_scale = radio_text_scale(primary_size);
                let primary_line_h =
                    (metrics.line_height_for(&primary_text, primary_size, Weight::Medium)
                        * primary_scale)
                        .ceil()
                        .max(1.0);
                let source_visible = presented.show_english && !presented.source_text.is_empty();
                let source_text = single_line(&presented.source_text);
                let source_size = metrics.px(Px::Source);
                let source_scale = radio_text_scale(source_size);
                let source_weight = source_weight(&source_text);
                let source_line_h = if source_visible {
                    (metrics.source_line_height(&source_text, source_size, source_weight)
                        * source_scale)
                        .ceil()
                        .max(1.0)
                } else {
                    0.0
                };
                let body_h = primary_line_h
                    + if source_visible {
                        SOURCE_GAP + source_line_h
                    } else {
                        0.0
                    };
                let row_h = RADIO_ICON_SIZE.max(body_h);
                let row_top = bg_rect.y + (row_space - row_h) * 0.5;
                let badge_reserve = if presented.text.is_empty() {
                    0.0
                } else {
                    speaker_width(presented.label, metrics)
                };
                let active = slot.input.is_some();
                let layout_settled = slot.layout_settled();
                let reading_len = presented.text.encode_utf16().count();
                let body_alpha = slot.body_level * plate_opacity;

                // Speaker column: 20px icon + colored "role:" label (no badge chip).
                if !presented.text.is_empty() {
                    let badge_x = row_x;
                    let badge_level = slot.badge_level * plate_opacity;
                    let icon_alpha = badge_level * (0.85 + 0.15 * slot.icon_pulse);
                    elements.push(Element::Image {
                        rect: Rect::new(
                            badge_x,
                            row_top + (row_h - RADIO_ICON_SIZE) * 0.5,
                            RADIO_ICON_SIZE,
                            RADIO_ICON_SIZE,
                        ),
                        name: speaker_icon(presented.role),
                        alpha: icon_alpha * metrics.ink_alpha(InkKind::Prefix),
                    });
                    let label_text = format!("{}:", presented.label);
                    let label_size = metrics.px(Px::Label);
                    let label_scale = radio_text_scale(label_size);
                    let label_w = metrics
                        .advance(&label_text, radio_drawn_size(label_size), Weight::Medium)
                        .ceil();
                    let label_h =
                        (metrics.line_height_for(&label_text, label_size, Weight::Medium)
                            * label_scale)
                            .ceil()
                            .max(1.0);
                    let label_y = if source_visible {
                        row_top + (row_h - label_h) * 0.5
                    } else {
                        row_top + (primary_line_h - label_h) * 0.5
                    };
                    let label_rect = Rect::new(
                        badge_x + RADIO_ICON_SIZE + SPEAKER_GAP,
                        label_y,
                        label_w.max(1.0),
                        label_h,
                    );
                    let tone =
                        metrics.ink(InkKind::Prefix, slot.tone.value.with_alpha(badge_level));
                    shadowed_text(
                        &mut elements,
                        TextRun {
                            rect: label_rect,
                            text: label_text,
                            size: label_size * label_scale,
                            weight: Weight::Medium,
                            color: tone,
                            align: Align::Left,
                            valign: VAlign::Middle,
                            offset_x: 0.0,
                            clip: None,
                        },
                    );
                }

                // Caption body column: primary + optional English source.
                let lead = if badge_reserve > 0.0 {
                    badge_reserve + INLINE_GAP
                } else {
                    0.0
                };
                let body_x = row_x + lead + slot.body_shift_x;
                let body_width = (row_width - lead).max(0.0);
                if !presented.text.is_empty() && body_width > 0.0 {
                    let draw = slot.ticker_primary.prepare(
                        now,
                        TickerInput {
                            text: &presented.text,
                            width: body_width,
                            size: primary_size,
                            weight: Weight::Medium,
                            visible: true,
                            running: active && slot.switch_phase != Phase::Out,
                            layout_settled,
                            reduced,
                            reset_key: &presented.key,
                            reading_len,
                            scale: primary_scale,
                        },
                        metrics,
                    );
                    let rect = Rect::new(body_x, row_top, body_width, primary_line_h);
                    shadowed_text(
                        &mut elements,
                        TextRun {
                            rect,
                            text: draw.text,
                            size: primary_size * primary_scale,
                            weight: Weight::Medium,
                            color: metrics.ink(
                                InkKind::Body,
                                primary_ink(&presented.text).with_alpha(body_alpha * draw.fade),
                            ),
                            align: Align::Left,
                            valign: VAlign::Middle,
                            offset_x: draw.x_offset,
                            clip: Some(rect),
                        },
                    );
                }
                if source_visible && body_width > 0.0 {
                    let source_top = row_top + primary_line_h + SOURCE_GAP;
                    let draw = slot.ticker_source.prepare(
                        now,
                        TickerInput {
                            text: &presented.source_text,
                            width: body_width,
                            size: source_size,
                            weight: source_weight,
                            visible: true,
                            running: active && slot.switch_phase != Phase::Out,
                            layout_settled,
                            reduced,
                            reset_key: &presented.key,
                            reading_len,
                            scale: source_scale,
                        },
                        metrics,
                    );
                    let rect = Rect::new(body_x, source_top, body_width, source_line_h);
                    shadowed_text(
                        &mut elements,
                        TextRun {
                            rect,
                            text: draw.text,
                            size: source_size * source_scale,
                            weight: source_weight,
                            color: metrics.ink(
                                InkKind::Body,
                                source_ink(&source_text).with_alpha(body_alpha * draw.fade),
                            ),
                            align: Align::Left,
                            valign: VAlign::Middle,
                            offset_x: draw.x_offset,
                            clip: Some(rect),
                        },
                    );
                }
            }

            elements.push(Element::PopClip);
        }

        CaptionFrame {
            visible: true,
            elements,
            bounds: Rect::new(0.0, 0.0, stack_width.max(0.0), stack_height.max(0.0)),
        }
    }

    pub(crate) fn update(
        &mut self,
        now: f64,
        items: &[CaptionItem],
        reduced: bool,
        design_width: f32,
        align_right: bool,
        metrics: &dyn Metrics,
    ) -> CaptionFrame {
        let limit = (design_width - 64.0).clamp(0.0, 620.0);
        let limits = Limits {
            min_width: 0.0,
            max_width: limit,
        };
        let limits_changed = self.limits.is_none_or(|old| {
            (old.min_width - limits.min_width).abs() > 0.0001
                || (old.max_width - limits.max_width).abs() > 0.0001
        });
        self.limits = Some(limits);

        self.sync(items, now, reduced);

        for index in 0..MAX_PLATES {
            let active = self.slots[index].input.is_some();
            let plate = &mut self.slots[index];
            if active != plate.active_prev {
                if active {
                    // QML 在 active 变 true 后 callLater(receiveCaption)；
                    // 这里统一在下面调用 receive。
                } else {
                    plate.stop_content_motion();
                    plate.pending = None;
                    plate.switch_phase = Phase::Idle;
                }
                plate.active_prev = active;
            }
            let retired = {
                plate.presence.refresh(active, now, reduced);
                plate.presence.step(now);
                plate.presence.retired
            };
            if retired {
                plate.clear_presentation();
            }
        }

        // 先推进上一帧已开始的动画（bodyOut 到点要提交 pending），再处理新输入。
        for index in 0..MAX_PLATES {
            let active = self.slots[index].input.is_some();
            self.slots[index].step(now, reduced, limits, metrics);
            let _ = active;
        }

        for index in 0..MAX_PLATES {
            let plate = &mut self.slots[index];
            if !plate.presence.shown {
                continue;
            }
            let active = plate.input.is_some();
            if !active {
                continue;
            }
            if limits_changed {
                plate.fit_width(now, reduced, limits, metrics);
            }
            if reduced {
                plate.finish_now(now, limits, metrics);
            } else {
                let item = plate.input.as_ref().expect("checked active").clone();
                plate.receive_caption(&item, now, reduced, limits, metrics);
            }
            plate.resize_frame(now, reduced, limits, metrics);
            plate.step(now, reduced, limits, metrics);
        }
        for index in 0..MAX_PLATES {
            self.slots[index].tone.step(now, reduced);
        }

        self.render(now, reduced, align_right, limits, metrics)
    }
}

/// 上游 `subtitleShadowTaps`：8 个角度 × 2 个半径 = 16 层黑色软阴影。
/// 内环半径 1.5、不透明度 0.27；外环半径 3、不透明度 0.08（角度偏移 22.5°）。
fn shadow_taps() -> Vec<ShadowTap> {
    let mut taps = Vec::with_capacity(16);
    for index in 0..8 {
        let angle = index as f32 * std::f32::consts::PI / 4.0;
        for (radius, angle_offset, alpha) in [
            (1.5_f32, 0.0_f32, 0.27_f32),
            (3.0, std::f32::consts::PI / 8.0, 0.08),
        ] {
            let angle = angle + angle_offset;
            taps.push(ShadowTap {
                dx: radius * angle.cos(),
                dy: radius * angle.sin(),
                alpha,
            });
        }
    }
    taps
}

/// 一段带 16 层软阴影的文字。阴影参数（层数、偏移、每层不透明度）与上游一致，
/// 由绘制层烘焙成一张位图后一次合成，不再在指令列表里展开 16 份黑色副本。
fn shadowed_text(elements: &mut Vec<Element>, run: TextRun) {
    if run.color.a <= 0.0 {
        return;
    }
    elements.push(Element::ShadowedText {
        run,
        taps: shadow_taps(),
        shadow: Color::rgba(0.0, 0.0, 0.0, 1.0),
    });
}

fn draw_speaker_icon(elements: &mut Vec<Element>, role: &str, x: f32, y: f32, ink: Color) {
    let stroke = |points: Vec<(f32, f32)>, closed: bool| Element::Polyline {
        points,
        color: ink,
        width: 1.2,
        closed,
        alpha: 1.0,
    };
    let rect_outline = |rx: f32, ry: f32, rw: f32, rh: f32| {
        vec![
            (x + rx, y + ry),
            (x + rx + rw, y + ry),
            (x + rx + rw, y + ry + rh),
            (x + rx, y + ry + rh),
        ]
    };
    match role {
        "dispatcher" => {
            // ctx.arc(6,5.5,4,Math.PI,0) + ctx.stroke()
            elements.push(Element::Circle {
                cx: x + 6.0,
                cy: y + 5.5,
                radius: 4.0,
                fill: None,
                stroke: Some(Stroke {
                    color: ink,
                    width: 1.2,
                }),
                alpha: 1.0,
                start_angle: std::f32::consts::PI,
                end_angle: 0.0,
            });
            elements.push(stroke(rect_outline(1.5, 5.5, 1.5, 3.5), true));
            elements.push(stroke(rect_outline(9.0, 5.5, 1.5, 3.5), true));
            elements.push(stroke(
                vec![(x + 9.5, y + 9.0), (x + 7.5, y + 10.5), (x + 5.5, y + 10.5)],
                false,
            ));
        }
        "officer" => {
            elements.push(stroke(rect_outline(3.0, 4.5, 6.0, 6.0), true));
            elements.push(stroke(vec![(x + 4.0, y + 4.5), (x + 4.0, y + 1.5)], false));
            elements.push(stroke(vec![(x + 5.0, y + 6.5), (x + 7.0, y + 6.5)], false));
            elements.push(Element::Rect {
                rect: Rect::new(x + 5.0, y + 8.5, 2.0, 1.0),
                color: ink,
            });
        }
        "air_dispatch" => {
            elements.push(stroke(vec![(x + 1.5, y + 3.0), (x + 10.5, y + 3.0)], false));
            elements.push(stroke(vec![(x + 6.0, y + 1.5), (x + 6.0, y + 9.0)], false));
            elements.push(stroke(
                vec![
                    (x + 2.0, y + 10.5),
                    (x + 6.0, y + 8.5),
                    (x + 10.0, y + 10.5),
                ],
                false,
            ));
        }
        _ => {
            for (rx, ry, rw, rh) in [
                (2.0, 6.0, 1.5, 5.0),
                (5.0, 1.0, 1.5, 10.0),
                (8.0, 4.0, 1.5, 7.0),
            ] {
                elements.push(Element::Rect {
                    rect: Rect::new(x + rx, y + ry, rw, rh),
                    color: ink,
                });
            }
        }
    }
}

fn role_for_speaker(speaker: &str) -> &'static str {
    match crate::police_status::speaker_kind(speaker) {
        crate::police_status::SpeakerKind::Dispatch => "dispatcher",
        crate::police_status::SpeakerKind::Ground => "officer",
        crate::police_status::SpeakerKind::AirSupport => "air_dispatch",
        crate::police_status::SpeakerKind::AirUnit => "air_unit",
        crate::police_status::SpeakerKind::Military => "military",
        _ => "",
    }
}

/// 把一条 HearClear 字幕按显示模式换成上游的 `policeInput`。
pub(crate) fn item_from_caption(
    caption: &crate::radio::Caption,
    display: crate::settings::Display,
    started_at: f64,
) -> Option<CaptionItem> {
    let source = caption.cue.source.as_str();
    let translation = caption.cue.translation.as_str();
    let (primary, show_english) = match display {
        crate::settings::Display::Translation => {
            let text = if translation.trim().is_empty() {
                source
            } else {
                translation
            };
            (text, false)
        }
        crate::settings::Display::Source => {
            let text = if source.trim().is_empty() {
                translation
            } else {
                source
            };
            (text, false)
        }
        crate::settings::Display::Bilingual => {
            let text = if translation.trim().is_empty() {
                source
            } else {
                translation
            };
            let show_english = !source.trim().is_empty()
                && !translation.trim().is_empty()
                && source != translation;
            (text, show_english)
        }
    };
    if primary.trim().is_empty() {
        return None;
    }
    let audio_id = caption.audio_id.clone();
    let base = if audio_id.is_empty() {
        primary
    } else {
        audio_id.as_str()
    };
    let identity = format!(
        "{base}\u{1d}{:.3}\u{1d}{:.3}\u{1d}{started_at:.3}",
        caption.cue.start, caption.cue.end
    );
    Some(CaptionItem {
        identity,
        audio_id,
        text: primary.to_owned(),
        source_text: source.to_owned(),
        role: role_for_speaker(&caption.cue.speaker),
        show_english,
        timestamp: started_at,
    })
}

fn normalized_caption_text(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|ch| {
            !ch.is_whitespace()
                && !matches!(
                    ch,
                    '，' | '。'
                        | '！'
                        | '？'
                        | '、'
                        | '；'
                        | '：'
                        | ','
                        | '.'
                        | '!'
                        | '?'
                        | ';'
                        | ':'
                        | '’'
                        | '\''
                )
        })
        .collect()
}

/// 上游 `visualOnlyMessage`：只有完整、明确的「目视 / 失去目视」短句才会
/// 被折叠进状态卡标题；战术语音原样保留。
fn visual_only_message(text: &str) -> &'static str {
    match normalized_caption_text(text).as_str() {
        "失去目视"
        | "失去目视继续搜索"
        | "lostvisual"
        | "lostvisualcontinuingthesearch"
        | "용의자놓침"
        | "용의자놓침수색계속" => "lost",
        "报告目视" | "恢复目视" | "已恢复目视" | "visualconfirmed" | "visualregained"
        | "용의자발견" | "용의자재발견" => "visual",
        _ => "",
    }
}

fn visual_report_text(item: &CaptionItem) -> String {
    if !visual_only_message(&item.source_text).is_empty() {
        item.source_text.clone()
    } else {
        item.text.clone()
    }
}

fn caption_mentions_search(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("搜索") || lower.contains("search") || lower.contains("수색")
}

/// 上游 `captionIsVisible`：目视类字幕如果已经由状态卡标题表达（或被更新的
/// 目视事实取代）就不再重复显示；军方字幕始终保留。
fn caption_is_visible(
    item: &CaptionItem,
    status: Option<&UpstreamStatus>,
    show_status: bool,
    time: f64,
) -> bool {
    if item.role == "military" {
        return true;
    }
    let Some(status) = status.filter(|status| show_status && !status.is_empty()) else {
        return true;
    };
    let latest = super::derived::latest_status_update(status, time);
    if latest < 0.0 || time - latest >= super::derived::STATUS_IDLE_TIMEOUT {
        return true;
    }
    let visual = status.visual.as_ref().filter(|visual| {
        !visual.state.is_empty() && super::derived::reported_at(visual.updated_at, time)
    });
    let Some(visual) = visual else {
        return true;
    };
    let visual_state = visual.state.as_str();
    let stale =
        !super::derived::is_fresh_enough(visual.updated_at, time, super::derived::FACT_EXPIRE);
    let confirmed = !stale && matches!(visual_state, "visual" | "regained");
    let plain = visual_report_text(item);
    let only = visual_only_message(&plain);
    if only.is_empty() {
        return true;
    }
    let merge_search = status.search.as_ref().is_some_and(|search| {
        search.state == "active" && super::derived::reported_at(search.updated_at, time)
    }) && visual_state == "lost";
    if !stale {
        let redundant = if only == "lost" {
            visual_state == "lost" && (!caption_mentions_search(&plain) || merge_search)
        } else {
            confirmed
        };
        if redundant {
            return false;
        }
    }
    let at = item.timestamp;
    let superseded = at >= 0.0
        && at < visual.updated_at
        && if only == "lost" {
            confirmed
        } else {
            visual_state == "lost"
        };
    !superseded
}

/// 从警频队列里按上游寿命、目视折叠与看板去重规则取出字幕条：新句在前、
/// 最多 `limit` 条。
///
/// 上游 `_PoliceCaptionStack` 在阅读/语音时长之外再补 450 ms 入场余量；
/// 超过这个期限的句子不再进入 `visibleCaptionInputs`。已显示在支援看板或
/// 通报里的同音频确认字幕会被隐藏；状态卡已用标题表达的目视类短句也会被
/// 折叠，避免同一条信息在屏幕上出现两遍。
pub(crate) fn items_from_feed_with<'a>(
    entries: impl IntoIterator<Item = &'a crate::police_feed::FeedEntry>,
    now: std::time::Instant,
    display: crate::settings::Display,
    limit: usize,
    status: Option<&UpstreamStatus>,
    board_asset_ids: &[String],
    show_status: bool,
    time: f64,
) -> Vec<CaptionItem> {
    let mut items: Vec<CaptionItem> = Vec::new();
    if limit == 0 {
        return items;
    }
    for entry in entries {
        if now >= entry.show_until {
            continue;
        }
        let age = now
            .saturating_duration_since(entry.arrived_at)
            .as_secs_f64();
        let reading = crate::police_feed::reading_seconds(&entry.broadcast.caption);
        if age >= reading + 0.45 {
            continue;
        }
        let Some(item) = item_from_caption(
            &entry.broadcast.caption,
            display,
            entry.broadcast.started_at,
        ) else {
            continue;
        };
        if show_status
            && !item.audio_id.is_empty()
            && board_asset_ids.iter().any(|id| id == &item.audio_id)
        {
            continue;
        }
        if !caption_is_visible(&item, status, show_status, time) {
            continue;
        }
        let key = slot_key(&item);
        if items.iter().any(|existing| slot_key(existing) == key) {
            continue;
        }
        items.push(item);
    }
    items.sort_by(|left, right| right.timestamp.total_cmp(&left.timestamp));
    items.truncate(limit);
    items
}

pub(crate) fn items_from_feed<'a>(
    entries: impl IntoIterator<Item = &'a crate::police_feed::FeedEntry>,
    now: std::time::Instant,
    display: crate::settings::Display,
    limit: usize,
) -> Vec<CaptionItem> {
    items_from_feed_with(entries, now, display, limit, None, &[], false, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeMetrics;

    impl Metrics for FakeMetrics {
        fn advance(&self, text: &str, size: f32, _weight: Weight) -> f32 {
            text.chars()
                .map(|ch| if ch.is_ascii() { size * 0.55 } else { size })
                .sum()
        }

        fn line_height(&self, size: f32, _weight: Weight) -> f32 {
            (size * 1.448).max(1.0)
        }

        fn line_height_for(&self, text: &str, size: f32, weight: Weight) -> f32 {
            if has_cjk(text) {
                self.line_height(size, weight)
            } else {
                (size * 1.171875).max(1.0)
            }
        }

        fn source_line_height(&self, text: &str, size: f32, weight: Weight) -> f32 {
            self.line_height_for(text, size, weight)
        }
    }

    fn item(identity: &str, text: &str, role: &'static str) -> CaptionItem {
        CaptionItem {
            identity: identity.to_owned(),
            audio_id: identity.to_owned(),
            text: text.to_owned(),
            source_text: String::new(),
            role,
            show_english: false,
            timestamp: 0.0,
        }
    }

    /// 只取正文/标签文本；阴影已并入 `ShadowedText`，不再有独立的黑色副本。
    fn texts(frame: &CaptionFrame) -> Vec<&str> {
        frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::ShadowedText { run, .. } | Element::Text(run) => Some(run.text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn main_run<'a>(frame: &'a CaptionFrame, text: &str) -> &'a TextRun {
        frame
            .elements
            .iter()
            .rev()
            .find_map(|element| match element {
                Element::ShadowedText { run, .. } | Element::Text(run) if run.text == text => {
                    Some(run)
                }
                _ => None,
            })
            .expect("main text run")
    }

    #[test]
    fn empty_input_renders_nothing() {
        let mut engine = CaptionEngine::default();
        let frame = engine.update(0.0, &[], false, 1920.0, false, &FakeMetrics);
        assert!(!frame.visible);
        assert!(frame.elements.is_empty());
    }

    #[test]
    fn one_caption_reveals_row_space_and_width_over_side_presence() {
        let mut engine = CaptionEngine::default();
        let items = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        let opening = engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        assert!(opening.visible);
        assert_eq!(opening.bounds.h, 2.0, "edge starts as a 2px seed");
        assert!(opening.elements.iter().any(|element| matches!(
            element,
            Element::RoundRect { fill: Some(fill), .. } if *fill == C_CAPTION_BG
        )));
        // 覆盖层按满高预留窗口，进场展开只裁切内容，预留高度不应逐帧变化。
        let opening_capacity = engine.capacity_height();
        let revealed = engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        assert!(revealed.visible);
        assert!(revealed.bounds.w >= 300.0);
        assert!(revealed.bounds.h >= 48.0, "{}", revealed.bounds.h);
        assert!(
            opening_capacity >= revealed.bounds.h,
            "capacity {opening_capacity} must cover full stack height {}",
            revealed.bounds.h
        );
        assert_eq!(
            engine.capacity_height(),
            opening_capacity,
            "reserved height stays stable while the row reveals"
        );
        let texts = texts(&revealed);
        assert!(texts.contains(&"调度中心:"));
        assert!(texts.contains(&"各单位注意，最后位置在旧码头。"));
        // 2.2.5.9 字幕条是直角平铺底板，无描边、无徽标框。
        let plate = revealed
            .elements
            .iter()
            .find_map(|element| match element {
                Element::RoundRect {
                    rect,
                    radius,
                    fill: Some(fill),
                    stroke,
                    ..
                } if *fill == C_CAPTION_BG => Some((rect, radius, stroke)),
                _ => None,
            })
            .expect("plate");
        assert_eq!(*plate.1, 0.0);
        assert!(plate.2.is_none());
        assert!(revealed.elements.iter().any(|element| matches!(
            element,
            Element::Image {
                name: "speaker-dispatcher",
                ..
            }
        )));
    }

    #[test]
    fn two_captions_stack_oldest_top_newest_bottom_with_8px_gap_and_dim_old() {
        let mut engine = CaptionEngine::default();
        let items = [
            item("new", "地面单位正在接近。", "officer"),
            item("old", "各单位注意，最后位置在旧码头。", "dispatcher"),
        ];
        engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        let frame = engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        assert!(frame.visible);
        let new_y = main_run(&frame, "地面单位正在接近。").rect.y;
        let old_y = main_run(&frame, "各单位注意，最后位置在旧码头。").rect.y;
        assert!(
            new_y > old_y,
            "2.2.5.9 newest row sits at bottom: {new_y} > {old_y}"
        );
        let bg: Vec<(Rect, f32)> = frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::RoundRect {
                    rect,
                    fill: Some(color),
                    ..
                } if color.r == C_CAPTION_BG.r
                    && color.g == C_CAPTION_BG.g
                    && color.b == C_CAPTION_BG.b =>
                {
                    Some((*rect, color.a))
                }
                _ => None,
            })
            .collect();
        assert_eq!(bg.len(), 2);
        assert!((bg[1].0.y - bg[0].0.bottom() - ROW_GAP).abs() < 0.01);
        // 旧句整条压到 0.5 不透明度，最新句保持 1.0。
        assert!(
            (bg[0].1 - C_CAPTION_BG.a * 0.5).abs() < 1e-3,
            "{:?}",
            bg[0].1
        );
        assert!((bg[1].1 - C_CAPTION_BG.a).abs() < 1e-3, "{:?}", bg[1].1);
    }

    #[test]
    fn older_plate_dim_surrounds_a_160ms_smooth_fade() {
        let mut engine = CaptionEngine::default();
        let items = [
            item("new", "地面单位正在接近。", "officer"),
            item("old", "各单位注意，最后位置在旧码头。", "dispatcher"),
        ];
        engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        let old_alpha = |frame: &CaptionFrame| -> f32 {
            frame
                .elements
                .iter()
                .find_map(|element| match element {
                    Element::RoundRect {
                        rect,
                        fill: Some(color),
                        ..
                    } if color.r == C_CAPTION_BG.r
                        && color.g == C_CAPTION_BG.g
                        && color.b == C_CAPTION_BG.b
                        && rect.y < 20.0 =>
                    {
                        Some(color.a)
                    }
                    _ => None,
                })
                .expect("old plate")
        };
        let opening = engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        assert!((old_alpha(&opening) - C_CAPTION_BG.a).abs() < 1e-3);
        let midpoint = engine.update(0.08, &items, false, 1920.0, false, &FakeMetrics);
        let mid = old_alpha(&midpoint);
        assert!(mid < C_CAPTION_BG.a - 1e-3, "fade started: {mid}");
        assert!(
            mid > C_CAPTION_BG.a * 0.5 + 1e-3,
            "fade still in progress: {mid}"
        );
        let done = engine.update(0.16, &items, false, 1920.0, false, &FakeMetrics);
        assert!((old_alpha(&done) - C_CAPTION_BG.a * 0.5).abs() < 1e-3);
        // Reduced motion snaps straight to the dimmed opacity.
        let mut reduced_engine = CaptionEngine::default();
        let frame = reduced_engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        assert!((old_alpha(&frame) - C_CAPTION_BG.a * 0.5).abs() < 1e-3);
    }

    #[test]
    fn overflow_keeps_only_three_physical_rows() {
        let mut engine = CaptionEngine::default();
        let items = [
            item("3", "第三条", "officer"),
            item("2", "第二条", "officer"),
            item("1", "第一条", "officer"),
            item("0", "第零条", "officer"),
        ];
        engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        let frame = engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        let bg_count = frame
            .elements
            .iter()
            .filter(|element| {
                matches!(element, Element::RoundRect { fill: Some(c), .. }
                    if c.r == C_CAPTION_BG.r && c.g == C_CAPTION_BG.g && c.b == C_CAPTION_BG.b)
            })
            .count();
        assert_eq!(bg_count, 3, "stack has three physical rows");
        let texts = texts(&frame);
        assert!(!texts.contains(&"第零条"));
        assert!(texts.contains(&"第三条"));
    }

    #[test]
    fn removed_caption_exits_and_clears_its_presentation() {
        let mut engine = CaptionEngine::default();
        let items = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        let exiting = engine.update(0.40, &[], false, 1920.0, false, &FakeMetrics);
        assert!(exiting.visible, "exit keeps the row while retracting");
        assert!(texts(&exiting).contains(&"各单位注意，最后位置在旧码头。"));
        let gone = engine.update(0.70, &[], false, 1920.0, false, &FakeMetrics);
        assert!(!gone.visible);
        assert!(engine.slots[0].presented.text.is_empty());
    }

    #[test]
    fn revised_caption_same_identity_fades_body_then_commits_and_enters() {
        let mut engine = CaptionEngine::default();
        let first = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        engine.update(0.0, &first, false, 1920.0, false, &FakeMetrics);
        engine.update(0.36, &first, false, 1920.0, false, &FakeMetrics);
        let revised = [item(
            "a",
            "各单位注意，最后位置在西风群岛旧码头。",
            "officer",
        )];
        let out = engine.update(0.40, &revised, false, 1920.0, false, &FakeMetrics);
        // 退场阶段仍是旧内容，正文正在淡出、徽标退场。
        assert!(texts(&out).contains(&"各单位注意，最后位置在旧码头。"));
        assert_eq!(engine.slots[0].switch_phase, Phase::Out);
        let committed = engine.update(0.47, &revised, false, 1920.0, false, &FakeMetrics);
        assert!(engine.slots[0].presented.key.contains("西风群岛旧码头"));
        assert_eq!(engine.slots[0].switch_phase, Phase::In);
        assert!(!texts(&committed).contains(&"各单位注意，最后位置在西风群岛旧码头。"));
        let entered = engine.update(0.65, &revised, false, 1920.0, false, &FakeMetrics);
        let texts_now = texts(&entered);
        assert!(texts_now.contains(&"各单位注意，最后位置在西风群岛旧码头。"));
        assert!(texts_now.contains(&"警员:"));
    }

    #[test]
    fn new_caption_key_takes_a_free_physical_row_while_old_one_retracts() {
        let mut engine = CaptionEngine::default();
        let first = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        engine.update(0.0, &first, false, 1920.0, false, &FakeMetrics);
        engine.update(0.36, &first, false, 1920.0, false, &FakeMetrics);
        let second = [item("b", "地面单位正在接近。", "officer")];
        let frame = engine.update(0.40, &second, false, 1920.0, false, &FakeMetrics);
        let texts_now = texts(&frame);
        assert!(texts_now.contains(&"地面单位正在接近。"), "{texts_now:?}");
        assert!(texts_now.contains(&"警员:"), "{texts_now:?}");
        assert!(texts_now.contains(&"各单位注意，最后位置在旧码头。"));
        assert!(engine.slots[0].presence.shown && !engine.slots[0].presence.active);
        assert!(engine.slots[1].presence.shown && engine.slots[1].presence.active);
        let gone = engine.update(0.75, &second, false, 1920.0, false, &FakeMetrics);
        assert!(!texts(&gone).contains(&"各单位注意，最后位置在旧码头。"));
    }

    #[test]
    fn display_mode_show_english_adds_second_ticker() {
        let mut engine = CaptionEngine::default();
        let mut value = item("a", "各单位注意。", "dispatcher");
        value.source_text = "All units, stand by.".to_owned();
        value.show_english = true;
        let frame = engine.update(0.36, &[value], false, 1920.0, false, &FakeMetrics);
        let texts = texts(&frame);
        assert!(texts.contains(&"各单位注意。"));
        assert!(texts.contains(&"All units, stand by."));
        let primary = frame
            .elements
            .iter()
            .find_map(|element| match element {
                Element::ShadowedText { run, .. } if run.text == "各单位注意。" => Some(run),
                _ => None,
            })
            .expect("primary");
        let source = main_run(&frame, "All units, stand by.");
        assert!(source.rect.y >= primary.rect.bottom() + 3.0);
        assert!((source.color.a - 0.55).abs() < 1e-3, "{:?}", source.color);
        assert_eq!(source.weight, Weight::Regular);
        // 中文原文：亮白、Medium 字重。
        let mut chinese = item("b", "各单位注意。", "dispatcher");
        chinese.source_text = "各单位注意，保持警戒。".to_owned();
        chinese.show_english = true;
        let mut engine = CaptionEngine::default();
        let frame = engine.update(0.0, &[chinese], true, 1920.0, false, &FakeMetrics);
        let original = main_run(&frame, "各单位注意，保持警戒。");
        assert_eq!(original.weight, Weight::Medium);
        assert!((original.color.r - 0xFA as f32 / 255.0).abs() < 1e-3);
        assert!((original.color.a - 1.0).abs() < 1e-3);
    }

    #[test]
    fn reduced_motion_pages_long_text_statically() {
        let mut engine = CaptionEngine::default();
        let items = [item(
            "a",
            "这是一个非常非常长的警频句子，用来测试没有动效时的静态分页显示是否工作正常并逐页推进。",
            "dispatcher",
        )];
        let first = engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        assert!(first.visible);
        let first_text = texts(&first)[1].to_owned();
        assert!(
            first_text.chars().count() < items[0].text.chars().count(),
            "{first_text}"
        );
        let later = engine.update(7.0, &items, true, 1920.0, false, &FakeMetrics);
        let later_text = texts(&later)[1].to_owned();
        assert_ne!(first_text, later_text);
    }

    #[test]
    fn reduced_motion_snaps_reveal_and_updates_without_tweening() {
        let mut engine = CaptionEngine::default();
        let items = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        let frame = engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        assert!(frame.visible);
        assert!(frame.bounds.h >= 40.0);
        let gone = engine.update(0.02, &[], true, 1920.0, false, &FakeMetrics);
        assert!(!gone.visible);
    }

    #[test]
    fn speaker_role_controls_badge_label_and_channel_ink() {
        let cases = [
            (
                "dispatcher",
                "调度中心:",
                C_DISPATCHER,
                "speaker-dispatcher",
            ),
            ("officer", "警员:", C_OFFICER, "speaker-officer"),
            ("air_dispatch", "空中支援:", C_AIR, "speaker-air"),
            ("air_unit", "空中单位:", C_AIR, "speaker-air-unit"),
            ("military", "军方:", C_MILITARY, "speaker-military"),
            ("", "警频:", C_OFFICER, "speaker-radio"),
        ];
        for (role, label, ink, icon) in cases {
            let mut engine = CaptionEngine::default();
            let items = [item("a", "测试文本", role)];
            let frame = engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
            let texts = texts(&frame);
            assert!(texts.contains(&label), "{role}: {texts:?}");
            let run = main_run(&frame, label);
            assert_eq!(run.color, ink, "{role}");
            assert!(
                frame
                    .elements
                    .iter()
                    .any(|element| matches!(element, Element::Image { name, .. } if *name == icon)),
                "{role} icon"
            );
        }
    }

    #[test]
    fn display_modes_pick_primary_and_show_english_like_upstream() {
        let caption = crate::radio::Caption {
            audio_id: "a1".to_owned(),
            podcast: false,
            predicted: false,
            cue: crate::radio::Cue {
                start: 1.0,
                end: 3.0,
                source: "All units, stand by.".to_owned(),
                translation: "各单位注意。".to_owned(),
                speaker: "dispatch".to_owned(),
            },
        };
        let translation =
            item_from_caption(&caption, crate::settings::Display::Translation, 0.0).unwrap();
        assert_eq!(translation.text, "各单位注意。");
        assert!(!translation.show_english);
        assert_eq!(translation.role, "dispatcher");

        let source = item_from_caption(&caption, crate::settings::Display::Source, 0.0).unwrap();
        assert_eq!(source.text, "All units, stand by.");
        assert!(!source.show_english);

        let both = item_from_caption(&caption, crate::settings::Display::Bilingual, 0.0).unwrap();
        assert_eq!(both.text, "各单位注意。");
        assert!(both.show_english);
        assert_eq!(both.source_text, "All units, stand by.");

        let mut empty = caption.clone();
        empty.cue.translation = "  ".to_owned();
        let fallback =
            item_from_caption(&empty, crate::settings::Display::Translation, 0.0).unwrap();
        assert_eq!(fallback.text, "All units, stand by.");
    }

    #[test]
    fn speaker_kinds_map_to_upstream_roles() {
        assert_eq!(role_for_speaker("dispatch"), "dispatcher");
        assert_eq!(role_for_speaker("调度中心"), "dispatcher");
        assert_eq!(role_for_speaker("officer"), "officer");
        assert_eq!(role_for_speaker("警员"), "officer");
        assert_eq!(role_for_speaker("heli"), "air_dispatch");
        assert_eq!(role_for_speaker("空中支援"), "air_dispatch");
        assert_eq!(role_for_speaker("military"), "military");
        assert_eq!(role_for_speaker("军方"), "military");
        assert_eq!(role_for_speaker("air_unit"), "air_unit");
        assert_eq!(role_for_speaker("空中单位"), "air_unit");
        assert_eq!(role_for_speaker(""), "");
    }

    #[test]
    fn feed_items_expire_after_reading_allowance_and_honor_limit() {
        let now = std::time::Instant::now();
        let caption = |id: &str, text: &str, speaker: &str| crate::radio::Caption {
            audio_id: id.to_owned(),
            podcast: false,
            predicted: false,
            cue: crate::radio::Cue {
                start: 0.0,
                end: 2.0,
                source: String::new(),
                translation: text.to_owned(),
                speaker: speaker.to_owned(),
            },
        };
        let entry = |c: crate::radio::Caption, age_ms: u64| crate::police_feed::FeedEntry {
            broadcast: crate::police_feed::Broadcast::new(c, 1.0),
            arrived_at: now - std::time::Duration::from_millis(age_ms),
            show_until: now + std::time::Duration::from_secs(60),
        };
        let fresh = entry(caption("a", "最新的通报。", "dispatch"), 1_000);
        let older = entry(caption("b", "上一条通报。", "officer"), 2_000);
        let stale = entry(caption("c", "已经过期的旧通报。", "heli"), 70_000);
        let entries = [stale, fresh, older];
        let items = items_from_feed(
            entries.iter(),
            now,
            crate::settings::Display::Translation,
            3,
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "最新的通报。");
        assert_eq!(items[0].role, "dispatcher");
        assert_eq!(items[1].text, "上一条通报。");
        let limited = items_from_feed(
            entries.iter(),
            now,
            crate::settings::Display::Translation,
            1,
        );
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].text, "最新的通报。");
    }

    /// 动态模式（上游 Veyra）下，上游算法同时给出主/副两条并发警频时，
    /// 两条各自占一行栈位同时上屏，较新的一条在底部。
    #[test]
    fn simultaneous_main_and_partner_captions_share_the_dynamic_stack() {
        let now = std::time::Instant::now();
        let caption = |id: &str, text: &str, speaker: &str| crate::radio::Caption {
            audio_id: id.to_owned(),
            podcast: false,
            predicted: false,
            cue: crate::radio::Cue {
                start: 0.0,
                end: 2.0,
                source: String::new(),
                translation: text.to_owned(),
                speaker: speaker.to_owned(),
            },
        };
        let entry = |c: crate::radio::Caption, started_at: f64| crate::police_feed::FeedEntry {
            broadcast: crate::police_feed::Broadcast::new(c, started_at),
            arrived_at: now,
            show_until: now + std::time::Duration::from_secs(24 * 60 * 60),
        };
        let entries = [
            entry(
                caption("main", "各单位注意，最后位置在旧码头。", "dispatch"),
                5.0,
            ),
            entry(caption("partner", "地面单位正在接近。", "officer"), 5.2),
        ];
        let items = items_from_feed(
            entries.iter(),
            now,
            crate::settings::Display::Translation,
            MAX_PLATES,
        );
        assert_eq!(items.len(), 2, "main and partner both survive");
        assert_eq!(items[0].audio_id, "partner");
        assert_eq!(items[1].audio_id, "main");
        let mut engine = CaptionEngine::default();
        engine.update(0.0, &items[..1], false, 1920.0, false, &FakeMetrics);
        engine.update(0.36, &items[..1], false, 1920.0, false, &FakeMetrics);
        // 另一条并发句到达后等它的正文入场动画走完，两条都应留在屏上。
        let frame = engine.update(0.60, &items, false, 1920.0, false, &FakeMetrics);
        let shown = texts(&frame);
        assert!(
            shown.contains(&"各单位注意，最后位置在旧码头。"),
            "{shown:?}"
        );
        assert!(shown.contains(&"地面单位正在接近。"), "{shown:?}");
        let old_y = main_run(&frame, "各单位注意，最后位置在旧码头。").rect.y;
        let new_y = main_run(&frame, "地面单位正在接近。").rect.y;
        assert!(new_y > old_y, "newest concurrent row at bottom");
    }

    fn visual_status(state: &str, updated_at: f64) -> UpstreamStatus {
        UpstreamStatus {
            visual: Some(super::super::model::Vision {
                state: state.to_owned(),
                detail: String::new(),
                updated_at,
                time_scope: String::new(),
            }),
            ..UpstreamStatus::default()
        }
    }

    fn with_search(mut status: UpstreamStatus, state: &str, updated_at: f64) -> UpstreamStatus {
        status.search = Some(super::super::model::Search {
            state: state.to_owned(),
            label: String::new(),
            updated_at,
        });
        status
    }

    fn timed_item(identity: &str, text: &str, role: &'static str, timestamp: f64) -> CaptionItem {
        let mut value = item(identity, text, role);
        value.timestamp = timestamp;
        value
    }

    #[test]
    fn military_captions_never_collapse_into_the_status_headline() {
        let status = visual_status("lost", 10.0);
        let mut military = timed_item("m", "失去目视", "military", 9.0);
        assert!(caption_is_visible(&military, Some(&status), true, 12.0));
        // 同一句由非军方角色说出时，状态卡已表达就折叠。
        let officer = timed_item("o", "失去目视", "officer", 9.0);
        assert!(!caption_is_visible(&officer, Some(&status), true, 12.0));
        military.source_text = "Lost visual".to_owned();
        assert!(caption_is_visible(&military, Some(&status), true, 12.0));
    }

    #[test]
    fn visual_only_captions_collapse_only_when_status_already_expresses_them() {
        let lost = visual_status("lost", 10.0);
        let confirmed = visual_status("visual", 10.0);
        let idle = visual_status("lost", 10.0);

        // 状态卡已在标题显示「失去目视」：目视短句折叠，含搜索词的战术句保留。
        assert!(!caption_is_visible(
            &timed_item("a", "失去目视", "officer", 11.0),
            Some(&lost),
            true,
            12.0
        ));
        assert!(caption_is_visible(
            &timed_item("b", "失去目视，继续搜索", "officer", 11.0),
            Some(&lost),
            true,
            12.0
        ));
        // 搜索仍在进行时，状态卡同时表达「失去目视 · 搜寻中」，搜索短句也折叠。
        let merging = with_search(lost.clone(), "active", 10.0);
        assert!(!caption_is_visible(
            &timed_item("b", "失去目视，继续搜索", "officer", 11.0),
            Some(&merging),
            true,
            12.0
        ));

        // 确认目视短句对应确认状态；非目视类语音始终保留。
        assert!(!caption_is_visible(
            &timed_item("c", "报告目视", "dispatcher", 11.0),
            Some(&confirmed),
            true,
            12.0
        ));
        assert!(caption_is_visible(
            &timed_item("d", "各单位注意", "dispatcher", 11.0),
            Some(&confirmed),
            true,
            12.0
        ));
        // 已知英文原文同样识别为目视短句。
        let mut english = timed_item("e", "各单位报告", "officer", 11.0);
        english.source_text = "Visual confirmed".to_owned();
        assert!(!caption_is_visible(&english, Some(&confirmed), true, 12.0));

        // 旧目视短句被更晚的相反状态事实取代后不再显示。
        assert!(!caption_is_visible(
            &timed_item("f", "失去目视", "officer", 9.0),
            Some(&confirmed),
            true,
            12.0
        ));
        assert!(!caption_is_visible(
            &timed_item("g", "报告目视", "officer", 9.0),
            Some(&lost),
            true,
            12.0
        ));
        // 时间戳晚于目视事实的句子是新的报告，不会被取代。
        assert!(caption_is_visible(
            &timed_item("h", "报告目视", "officer", 11.0),
            Some(&lost),
            true,
            12.0
        ));

        // 状态卡关闭或已闲置时不做目视折叠。
        assert!(caption_is_visible(
            &timed_item("i", "失去目视", "officer", 11.0),
            Some(&lost),
            false,
            12.0
        ));
        assert!(caption_is_visible(
            &timed_item("j", "失去目视", "officer", 11.0),
            Some(&idle),
            true,
            41.0
        ));

        // 目视事实过期、状态卡靠其他事实保持活跃时，不再按过期目视折叠。
        let stale = UpstreamStatus {
            visual: Some(super::super::model::Vision {
                state: "lost".to_owned(),
                detail: String::new(),
                updated_at: 10.0,
                time_scope: String::new(),
            }),
            search: Some(super::super::model::Search {
                state: "active".to_owned(),
                label: String::new(),
                updated_at: 55.0,
            }),
            ..UpstreamStatus::default()
        };
        assert!(caption_is_visible(
            &timed_item("k", "失去目视", "officer", 11.0),
            Some(&stale),
            true,
            58.0
        ));
    }

    #[test]
    fn board_asset_ids_hide_confirmed_captions_only_while_the_status_card_is_shown() {
        let now = std::time::Instant::now();
        let caption = |id: &str| crate::radio::Caption {
            audio_id: id.to_owned(),
            podcast: false,
            predicted: false,
            cue: crate::radio::Cue {
                start: 0.0,
                end: 2.0,
                source: String::new(),
                translation: "地面单位正在接近。".to_owned(),
                speaker: "officer".to_owned(),
            },
        };
        let entry = |id: &str, started_at: f64| crate::police_feed::FeedEntry {
            broadcast: crate::police_feed::Broadcast::new(caption(id), started_at),
            arrived_at: now,
            show_until: now + std::time::Duration::from_secs(60),
        };
        let entries = [entry("on-board", 5.0), entry("radio-only", 4.0)];
        let board = vec!["on-board".to_owned()];
        let shown = items_from_feed_with(
            entries.iter(),
            now,
            crate::settings::Display::Translation,
            3,
            None,
            &board,
            true,
            0.0,
        );
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].audio_id, "radio-only");
        let hidden = items_from_feed_with(
            entries.iter(),
            now,
            crate::settings::Display::Translation,
            3,
            None,
            &board,
            false,
            0.0,
        );
        assert_eq!(hidden.len(), 2);
        assert_eq!(hidden[0].audio_id, "on-board");
    }

    #[test]
    fn caption_text_carries_sixteen_soft_shadow_taps_and_a_capped_plate_width() {
        let mut engine = CaptionEngine::default();
        let items = [item("a", "各单位注意，最后位置在旧码头。", "dispatcher")];
        engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        let frame = engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        let shadowed: Vec<&Vec<ShadowTap>> = frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::ShadowedText { taps, .. } => Some(taps),
                _ => None,
            })
            .collect();
        // 两段文字（角色标签与正文）各 8 个角度 × 2 个半径 = 16 层阴影。
        assert_eq!(shadowed.len(), 2);
        for taps in &shadowed {
            assert_eq!(taps.len(), 16);
            // 内环半径 1.5 @ 0.27，外环半径 3 @ 0.08（与上游 subtitleShadowTaps 一致）。
            let inner: Vec<_> = taps
                .iter()
                .filter(|tap| (tap.alpha - 0.27).abs() < 1e-6)
                .collect();
            let outer: Vec<_> = taps
                .iter()
                .filter(|tap| (tap.alpha - 0.08).abs() < 1e-6)
                .collect();
            assert_eq!((inner.len(), outer.len()), (8, 8));
            for tap in inner {
                assert!(((tap.dx * tap.dx + tap.dy * tap.dy).sqrt() - 1.5).abs() < 1e-3);
            }
            for tap in outer {
                assert!(((tap.dx * tap.dx + tap.dy * tap.dy).sqrt() - 3.0).abs() < 1e-3);
            }
        }
        assert_eq!(texts(&frame).len(), 2);

        let long = "这是一个非常非常长的警频句子，用来测试字幕底板宽度会被上限截断而不是无限延伸直到超出屏幕之外。";
        let mut engine = CaptionEngine::default();
        let items = [item("a", long, "dispatcher")];
        let frame = engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        assert_eq!(frame.bounds.w, 620.0);
    }

    #[test]
    fn long_line_scrolls_after_pauses() {
        let mut engine = CaptionEngine::default();
        let long =
            "这是一个非常非常长的警频句子，用来测试标题滚动动画是否在暂停之后开始移动并最终到场。";
        let items = [item("a", long, "dispatcher")];
        let frame0 = engine.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        let _ = frame0;
        // reduced motion path pages; use motion path instead
        let mut engine = CaptionEngine::default();
        let frame = engine.update(0.0, &items, false, 1920.0, false, &FakeMetrics);
        let run = main_run(&frame, long);
        assert_eq!(run.offset_x, 0.0);
        engine.update(0.36, &items, false, 1920.0, false, &FakeMetrics);
        let moving = engine.update(2.5, &items, false, 1920.0, false, &FakeMetrics);
        let run = main_run(&moving, long);
        assert!(
            run.offset_x < 0.0,
            "ticker must have scrolled: {}",
            run.offset_x
        );
    }

    #[test]
    fn right_aligned_plate_reveals_from_the_right_while_content_stays_fixed() {
        let plate_rect = |frame: &CaptionFrame| -> Rect {
            frame
                .elements
                .iter()
                .find_map(|element| match element {
                    Element::RoundRect {
                        rect,
                        fill: Some(color),
                        ..
                    } if color.r == C_CAPTION_BG.r
                        && color.g == C_CAPTION_BG.g
                        && color.b == C_CAPTION_BG.b =>
                    {
                        Some(*rect)
                    }
                    _ => None,
                })
                .expect("caption plate")
        };
        let items = [item("a", "右对齐字幕", "dispatcher")];
        let mut full_engine = CaptionEngine::default();
        full_engine.update(0.0, &items, false, 1920.0, true, &FakeMetrics);
        let full = full_engine.update(0.36, &items, false, 1920.0, true, &FakeMetrics);
        let full_plate = plate_rect(&full);
        let full_text_x = main_run(&full, "右对齐字幕").rect.x;

        let mut partial_engine = CaptionEngine::default();
        partial_engine.update(0.0, &items, false, 1920.0, true, &FakeMetrics);
        let partial = partial_engine.update(0.05, &items, false, 1920.0, true, &FakeMetrics);
        let partial_plate = plate_rect(&partial);
        assert!(
            partial_plate.w < full_plate.w - 1.0,
            "plate should still be revealing: {} < {}",
            partial_plate.w,
            full_plate.w
        );
        assert!(
            (partial_plate.x + partial_plate.w - partial.bounds.w).abs() < 0.01,
            "revealed plate stays anchored to the right edge: {} + {} != {}",
            partial_plate.x,
            partial_plate.w,
            partial.bounds.w
        );
        assert!(
            partial_plate.x > full_plate.x + 1.0,
            "right-aligned plate grows leftwards: {} vs {}",
            partial_plate.x,
            full_plate.x
        );
        assert!(
            (main_run(&partial, "右对齐字幕").rect.x - full_text_x).abs() < 0.01,
            "content must not follow the reveal edge"
        );
    }

    #[test]
    fn hangul_is_cjk_for_font_metrics_but_not_chinese_primary_ink() {
        assert!(has_cjk("안녕하세요"));
        assert!(!is_chinese_caption("안녕하세요"));
        assert_ne!(primary_ink("안녕하세요"), C_PRIMARY_CHINESE);
        assert_eq!(primary_ink("警频"), C_PRIMARY_CHINESE);
        // 上游 `captionFont` 的正则只含 Hangul + Han，假名不算 CJK 行高。
        assert!(!has_cjk("カタカナ"));
        assert!(!is_chinese_caption("カタカナ"));
    }
    use crate::police_status::upstream::UpstreamLook;

    struct LookMetrics(UpstreamLook);

    impl Metrics for LookMetrics {
        fn advance(&self, text: &str, size: f32, weight: Weight) -> f32 {
            FakeMetrics.advance(text, size, weight)
        }

        fn line_height(&self, size: f32, weight: Weight) -> f32 {
            FakeMetrics.line_height(size, weight)
        }

        fn look(&self) -> Option<&UpstreamLook> {
            Some(&self.0)
        }
    }

    #[test]
    fn appearance_settings_override_caption_sizes_and_inks() {
        let mut engine = CaptionEngine::default();
        let mut entry = item("a", "各单位注意，最后位置在旧码头。", "officer");
        entry.source_text = "All units, last seen at the old pier.".to_owned();
        entry.show_english = true;
        let look = UpstreamLook {
            caption: 30.0,
            label: 16.0,
            source: 12.0,
            prefix_color: Some([255, 0, 0]),
            prefix_opacity: 0.5,
            body_color: Some([0, 255, 0]),
            body_opacity: 0.25,
            ..UpstreamLook::default()
        };
        let metrics = LookMetrics(look);
        let frame = engine.update(0.0, &[entry], true, 1920.0, false, &metrics);
        let label = main_run(&frame, "警员:");
        assert!(
            (label.size - 16.0 * (1.0 - 1.5 / 16.0)).abs() < 0.01,
            "{}",
            label.size
        );
        assert_eq!(
            [label.color.r, label.color.g, label.color.b],
            [1.0, 0.0, 0.0]
        );
        assert!((label.color.a - 0.5).abs() < 1e-3, "{}", label.color.a);

        let body = main_run(&frame, "各单位注意，最后位置在旧码头。");
        assert!(
            (body.size - 30.0 * (1.0 - 1.5 / 30.0)).abs() < 0.01,
            "{}",
            body.size
        );
        assert_eq!([body.color.r, body.color.g, body.color.b], [0.0, 1.0, 0.0]);
        assert!((body.color.a - 0.25).abs() < 1e-3, "{}", body.color.a);

        let source = main_run(&frame, "All units, last seen at the old pier.");
        assert!(
            (source.size - 12.0 * (1.0 - 1.5 / 12.0)).abs() < 0.01,
            "{}",
            source.size
        );
        assert_eq!(
            [source.color.r, source.color.g, source.color.b],
            [0.0, 1.0, 0.0]
        );
        assert!(
            source.color.a <= 0.25 + 1e-3 && source.color.a > 0.0,
            "{}",
            source.color.a
        );
    }

    #[test]
    fn narrower_design_width_reflows_the_caption_plate_to_the_preview_box() {
        let items = [item(
            "a",
            "各单位注意，最后位置在旧码头，请附近的单位立即前往支援。",
            "dispatcher",
        )];
        let mut wide = CaptionEngine::default();
        let wide_frame = wide.update(0.0, &items, true, 1920.0, false, &FakeMetrics);
        let mut narrow = CaptionEngine::default();
        let narrow_frame = narrow.update(0.0, &items, true, 300.0, false, &FakeMetrics);
        assert!(wide_frame.visible && narrow_frame.visible);
        // max_width = (design_width - 64).clamp(0, 620)：300 设计宽度 → 上限 236。
        assert!(
            narrow_frame.bounds.w <= 236.0 + 1e-3,
            "{}",
            narrow_frame.bounds.w
        );
        assert!(
            narrow_frame.bounds.w < wide_frame.bounds.w - 1.0,
            "{} vs {}",
            narrow_frame.bounds.w,
            wide_frame.bounds.w
        );
    }
}
