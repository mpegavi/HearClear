//! 上游状态卡的运行状态机：可见性、空闲退出、支援队列/横幅、几何阻尼、
//! 事实动效、位置滚动与矢量布局。

mod content;

use std::collections::{BTreeMap, BTreeSet};

use super::derived::*;
use super::model::{
    is_visible_support_unit, Deployment, Location, Mobility, Person, UpstreamStatus,
};
use super::scene::{Align, Color, Element, Metrics, Rect, Stroke, TextRun, VAlign, Weight};

const SIDE_ENTER_MS: f64 = 360.0;
const SIDE_EXIT_MS: f64 = 300.0;
const FACT_ENTER_DELAY_MS: f64 = 35.0;
const PEOPLE_ENTER_DELAY_MS: f64 = 40.0;
const FACT_ENTER_MS: f64 = 140.0;
const FACT_EXIT_MS: f64 = 90.0;
const SUPPORT_HOLD_SEC: f64 = 2.0;
const DEPLOY_RETIRE_SEC: f64 = 0.09;
const GEOMETRY_HOLD_SEC: f64 = 0.05;
const OMEGA: f64 = 28.0;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Input {
    pub wall: f64,
    pub audio_now: f64,
    pub reduced_motion: bool,
    pub caption_visible: bool,
    pub has_video_area: bool,
}

pub(crate) struct Frame {
    pub visible: bool,
    pub elements: Vec<Element>,
    pub bounds: Rect,
    pub card: Option<Rect>,
    pub banner: Option<Rect>,
}

#[derive(Clone, Copy, Debug)]
struct Tween {
    start: f64,
    from: f32,
    to: f32,
    duration: f64,
}

impl Tween {
    fn at(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return self.to;
        }
        let t = ((now - self.start) / self.duration).clamp(0.0, 1.0) as f32;
        self.from + (self.to - self.from) * t
    }

    fn done(&self, now: f64) -> bool {
        now >= self.start + self.duration
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Side {
    active: bool,
    shown: bool,
    progress: f32,
    motion: Option<Tween>,
    entering: bool,
    exiting: bool,
    retired: bool,
}

impl Side {
    fn refresh(&mut self, active: bool, now: f64, reduced: bool, enter_ms: f64, exit_ms: f64) {
        self.retired = false;
        if reduced {
            if self.active && !active {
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
        self.active = active;
        if active {
            if !self.shown {
                self.shown = true;
                self.progress = 0.0;
                self.motion = Some(Tween {
                    start: now,
                    from: 0.0,
                    to: 1.0,
                    duration: enter_ms / 1000.0,
                });
            } else if self.progress < 1.0 && self.motion.is_none() {
                self.motion = Some(Tween {
                    start: now,
                    from: self.progress,
                    to: 1.0,
                    duration: (enter_ms * f64::from(1.0 - self.progress)) / 1000.0,
                });
            }
        } else if self.shown {
            if self.motion.is_none_or(|motion| motion.to != 0.0) {
                self.motion = Some(Tween {
                    start: now,
                    from: self.progress,
                    to: 0.0,
                    duration: (exit_ms * f64::from(self.progress)) / 1000.0,
                });
            }
        }
    }

    fn step(&mut self, now: f64) {
        if let Some(motion) = self.motion {
            self.progress = motion.at(now).clamp(0.0, 1.0);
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

#[derive(Clone, Copy, Debug)]
struct FactPresence {
    was_active: bool,
    shown: bool,
    level: f32,
    lift: f32,
    enter_at: Option<f64>,
    enter_from: f32,
    enter_lift_from: f32,
    exit_start: Option<f64>,
    exit_from_level: f32,
    exit_from_lift: f32,
}

impl Default for FactPresence {
    fn default() -> Self {
        Self {
            was_active: false,
            shown: false,
            level: 0.0,
            lift: 0.0,
            enter_at: None,
            enter_from: 0.0,
            enter_lift_from: 4.0,
            exit_start: None,
            exit_from_level: 0.0,
            exit_from_lift: 0.0,
        }
    }
}

impl FactPresence {
    fn update(&mut self, active: bool, now: f64, reduced: bool, delay_ms: f64) -> (bool, f32, f32) {
        if reduced {
            self.was_active = active;
            self.shown = active;
            self.level = if active { 1.0 } else { 0.0 };
            self.lift = 0.0;
            self.enter_at = None;
            self.exit_start = None;
            return (self.shown, self.level, self.lift);
        }
        if active {
            self.exit_start = None;
            if !self.was_active {
                self.was_active = true;
                if !self.shown {
                    self.level = 0.0;
                    self.lift = 4.0;
                }
                self.shown = true;
                self.enter_from = self.level;
                self.enter_lift_from = self.lift;
                self.enter_at = Some(now + delay_ms / 1000.0);
            }
        } else if self.was_active {
            self.was_active = false;
            self.enter_at = None;
            self.exit_start = Some(now);
            self.exit_from_level = self.level;
            self.exit_from_lift = self.lift;
        }
        if active {
            if let Some(start) = self.enter_at {
                if now >= start {
                    let t = ((now - start) / (FACT_ENTER_MS / 1000.0)).clamp(0.0, 1.0) as f32;
                    let eased = out_cubic(t);
                    self.level = self.enter_from + (1.0 - self.enter_from) * eased;
                    self.lift = self.enter_lift_from + (0.0 - self.enter_lift_from) * eased;
                    if t >= 1.0 {
                        self.enter_at = None;
                    }
                }
            } else {
                self.level = 1.0;
                self.lift = 0.0;
            }
        } else if let Some(start) = self.exit_start {
            let t = ((now - start) / (FACT_EXIT_MS / 1000.0)).clamp(0.0, 1.0) as f32;
            // 上游：level -> 0（OutQuad，90ms），lift -> -2（OutCubic，90ms）。
            let fade = 1.0 - out_quad(t);
            let shift = out_cubic(t);
            self.level = self.exit_from_level * fade;
            self.lift = self.exit_from_lift + (-2.0 - self.exit_from_lift) * shift;
            if t >= 1.0 {
                self.exit_start = None;
                self.shown = false;
                self.level = 0.0;
            }
        }
        (self.shown, self.level, self.lift)
    }
}

fn out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).clamp(0.0, 1.0).powi(3)
}

fn out_quad(t: f32) -> f32 {
    1.0 - (1.0 - t).clamp(0.0, 1.0).powi(2)
}

#[derive(Clone, Debug)]
struct Motion {
    level: f32,
    lift: f32,
    highlight: f32,
    start: Option<f64>,
    level_from: f32,
    lift_from: f32,
    highlight_from: f32,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            level: 1.0,
            lift: 0.0,
            highlight: 0.0,
            start: None,
            level_from: 1.0,
            lift_from: 0.0,
            highlight_from: 0.0,
        }
    }
}

impl Motion {
    /// `changed`: Some(true) 为 revision 改变，Some(false) 同 revision，
    /// None 为不可用/空 revision（上游 FactMotion 此时不记录 revision）。
    fn update(&mut self, changed: Option<bool>, now: f64, reduced: bool) -> (f32, f32, f32) {
        if reduced {
            self.start = None;
            self.level = 1.0;
            self.lift = 0.0;
            self.highlight = 0.0;
            return (1.0, 0.0, 0.0);
        }
        if changed == Some(true) {
            self.start = None;
            self.level = self.level.min(0.45);
            self.lift = 2.0;
            self.highlight = self.highlight.max(0.13);
            self.start = Some(now);
            self.level_from = self.level;
            self.lift_from = self.lift;
            self.highlight_from = self.highlight;
        }
        if let Some(start) = self.start {
            let elapsed = (now - start).max(0.0);
            let t = (elapsed / 0.12).clamp(0.0, 1.0) as f32;
            let eased = out_cubic(t);
            self.level = self.level_from + (1.0 - self.level_from) * eased;
            self.lift = self.lift_from * (1.0 - eased);
            let ht = (elapsed / 0.7).clamp(0.0, 1.0) as f32;
            self.highlight = self.highlight_from * (1.0 - out_cubic(ht));
            if elapsed >= 0.7 {
                self.start = None;
                self.level = 1.0;
                self.lift = 0.0;
                self.highlight = 0.0;
            }
        }
        (self.level.clamp(0.0, 1.0), self.lift, self.highlight)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Damped {
    value: f32,
    velocity: f32,
    target: f32,
    ready: bool,
}

impl Damped {
    fn snap(&mut self, target: f32) {
        self.value = target;
        self.velocity = 0.0;
        self.target = target;
        self.ready = true;
    }

    fn is_animating(&self) -> bool {
        self.ready && ((self.value - self.target).abs() > 0.01 || self.velocity.abs() > 0.1)
    }

    fn step(&mut self, target: f32, dt: f64, reduced: bool, deferred: bool, settle_hidden: bool) {
        self.target = target;
        if !self.ready {
            self.snap(target);
            return;
        }
        if reduced || settle_hidden {
            self.snap(target);
            return;
        }
        if deferred {
            return;
        }
        if (self.value - target).abs() <= 0.01 && self.velocity.abs() <= 0.1 {
            self.snap(target);
            return;
        }
        let diff = f64::from(self.value - target);
        let c = f64::from(self.velocity) + OMEGA * diff;
        let decay = (-OMEGA * dt).exp();
        self.value = (f64::from(target) + (diff + c * dt) * decay) as f32;
        self.velocity = ((f64::from(self.velocity) - OMEGA * c * dt) * decay) as f32;
        if (self.value - target).abs() < 0.01 && self.velocity.abs() < 0.1 {
            self.snap(target);
        }
    }
}

#[derive(Clone, Debug)]
struct ChipModel {
    unit: String,
    fact: Deployment,
    retiring: bool,
    retire_at: Option<f64>,
    glow_start: Option<f64>,
    prev_phase: String,
    active_slot: usize,
    x: Damped,
    y: Damped,
    w: Damped,
}

#[derive(Clone, Debug)]
struct PersonModel {
    column_key: String,
    fact: AppearanceColumn,
    retiring: bool,
    retire_at: Option<f64>,
    active_slot: usize,
    x: Damped,
    y: Damped,
    w: Damped,
}

#[derive(Clone, Debug, Default)]
struct Ticker {
    text: String,
    overflow: f32,
    started: f64,
    reduced: bool,
}

pub(crate) struct Engine {
    status: Side,
    major: Side,
    major_content: Option<Deployment>,
    displayed: Option<UpstreamStatus>,
    displayed_signature: String,
    retained_status_time: f64,
    fact_revisions: BTreeMap<String, String>,
    motions: BTreeMap<String, Motion>,
    presences: BTreeMap<String, FactPresence>,
    text_colors: BTreeMap<String, ColorFade>,
    card_w: Damped,
    card_h: Damped,
    slot_h: Damped,
    major_h: Damped,
    settled: Vec<Deployment>,
    retained_deployments: Vec<Deployment>,
    queue: Vec<Deployment>,
    notice: Option<Deployment>,
    seen: BTreeMap<String, String>,
    hold_until: BTreeMap<String, f64>,
    notice_hold_end: Option<f64>,
    transition: Option<Tween>,
    available_deployments: Vec<Deployment>,
    available_support: Vec<Deployment>,
    chips: Vec<ChipModel>,
    people: Vec<PersonModel>,
    garment_y: BTreeMap<String, Damped>,
    ticker: Ticker,
    layout_settled: bool,
    ticker_layout_ready: bool,
    wanted_pulse_start: Option<f64>,
    pulse_active: bool,
    resting_opacity: f32,
    resting_start: f64,
    structure: BTreeSet<String>,
    geometry_hold_until: f64,
    last_wall: Option<f64>,
    first_frame: bool,
    input_visible: bool,
    reduced_motion: bool,
    pub(crate) last_bounds: Option<Rect>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            status: Side::default(),
            major: Side::default(),
            major_content: None,
            displayed: None,
            displayed_signature: String::new(),
            retained_status_time: 0.0,
            fact_revisions: BTreeMap::new(),
            motions: BTreeMap::new(),
            presences: BTreeMap::new(),
            text_colors: BTreeMap::new(),
            card_w: Damped::default(),
            card_h: Damped::default(),
            slot_h: Damped::default(),
            major_h: Damped::default(),
            settled: Vec::new(),
            retained_deployments: Vec::new(),
            queue: Vec::new(),
            notice: None,
            seen: BTreeMap::new(),
            hold_until: BTreeMap::new(),
            notice_hold_end: None,
            transition: None,
            available_deployments: Vec::new(),
            available_support: Vec::new(),
            chips: Vec::new(),
            people: Vec::new(),
            garment_y: BTreeMap::new(),
            ticker: Ticker::default(),
            layout_settled: true,
            ticker_layout_ready: false,
            wanted_pulse_start: None,
            pulse_active: false,
            resting_opacity: 0.88,
            resting_start: 0.0,
            structure: BTreeSet::new(),
            geometry_hold_until: 0.0,
            last_wall: None,
            first_frame: true,
            input_visible: false,
            reduced_motion: false,
            last_bounds: None,
        }
    }
}

impl Engine {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.status.shown || self.major.shown || self.transition.is_some()
    }

    fn layout_animating(&self) -> bool {
        self.card_w.is_animating()
            || self.card_h.is_animating()
            || self.slot_h.is_animating()
            || self.major_h.is_animating()
            || self.people.iter().any(|person| {
                !person.retiring
                    && (person.x.is_animating()
                        || person.y.is_animating()
                        || person.w.is_animating())
            })
            || self.chips.iter().any(|chip| {
                !chip.retiring
                    && (chip.x.is_animating() || chip.y.is_animating() || chip.w.is_animating())
            })
            || self.garment_y.values().any(Damped::is_animating)
    }

    fn reset_presentation(&mut self) {
        self.displayed = None;
        self.displayed_signature.clear();
        self.fact_revisions.clear();
        self.text_colors.clear();
        self.retained_deployments.clear();
        self.motions.clear();
        self.presences.clear();
        self.structure.clear();
    }

    pub(crate) fn update(
        &mut self,
        input: Input,
        snapshot: Option<&UpstreamStatus>,
        caption_audio_ids: &[String],
        metrics: &dyn Metrics,
    ) -> Frame {
        let now = input.wall;
        let reduced = input.reduced_motion;
        let dt = self
            .last_wall
            .map_or(1.0 / 60.0, |last| (now - last).clamp(0.0, 0.05));
        self.last_wall = Some(now);
        self.reduced_motion = reduced;

        // 空快照：与上游一致，卡片按 sideExitMs 淡出并保留最后内容，退场完成才清空。
        let empty = snapshot.is_none_or(UpstreamStatus::is_empty);
        let mut visible = false;
        if !empty {
            let snapshot = snapshot.expect("checked non-empty");

            // 支援单位的显示寿命（最短 20 秒；字幕播放时可延长）。
            self.update_holds(snapshot, input.audio_now, caption_audio_ids);

            // 计时器：通知停留 2 秒后转入芯片，过渡 300ms 后收尾。
            self.tick_support_timers(now, reduced);

            // 计算支持项与队列状态。
            self.synchronize_support(snapshot, input, now, reduced);

            // 状态卡可见性（上游 inputStatusVisible）。
            let available_units: Vec<String> = self
                .available_deployments
                .iter()
                .map(|item| item.unit.clone())
                .collect();
            visible = input.has_video_area
                && input_status_visible(snapshot, input.audio_now, &available_units, &self.settled);
            self.input_visible = visible;

            // refreshStatusPresentation
            let event = self.notice.clone();
            if visible {
                self.retained_status_time = input.audio_now;
                let next_retained: Vec<Deployment> = self
                    .settled
                    .iter()
                    .filter(|item| {
                        self.available_deployments
                            .iter()
                            .any(|current| current.unit == item.unit)
                    })
                    .cloned()
                    .collect();
                if next_retained != self.retained_deployments {
                    self.retained_deployments = next_retained;
                }
                let signature = format!("{snapshot:?}");
                if self.displayed.is_none() || signature != self.displayed_signature {
                    self.displayed_signature = signature;
                    self.prepare_geometry(snapshot, now, reduced);
                    self.displayed = Some(snapshot.clone());
                }
            } else if self.displayed.is_some() && !self.status.shown {
                self.displayed_signature.clear();
                self.displayed = None;
                self.fact_revisions.clear();
                self.text_colors.clear();
            }
            if event.is_some() {
                self.major_content = event;
            }
        } else {
            self.input_visible = false;
            self.notice = None;
        }
        self.status.active = visible;
        self.major.active = !empty && self.notice.is_some();

        // 侧栏/横幅入场、退场。
        self.status
            .refresh(visible, now, reduced, SIDE_ENTER_MS, SIDE_EXIT_MS);
        self.status.step(now);
        self.major
            .refresh(self.major.active, now, reduced, SIDE_ENTER_MS, SIDE_EXIT_MS);
        self.major.step(now);
        if self.major.retired {
            self.major_content = None;
        }
        if self.status.retired {
            if empty {
                self.reset_presentation();
                self.settled.clear();
                self.retained_deployments.clear();
                self.queue.clear();
                self.seen.clear();
                self.hold_until.clear();
                self.transition = None;
                self.notice_hold_end = None;
                self.ticker_layout_ready = false;
                self.chips.clear();
                self.people.clear();
                self.garment_y.clear();
            } else if !self.input_visible {
                self.displayed_signature.clear();
                self.displayed = None;
                self.fact_revisions.clear();
                self.text_colors.clear();
            }
        }

        // 通缉脉冲。
        let display_time = if self.status.exiting {
            self.retained_status_time
        } else {
            input.audio_now
        };
        let display_status = self.displayed.clone();
        let has_any = visible;
        let wanted_state = display_status
            .as_ref()
            .map(|status| wanted_display_state(status, display_time))
            .unwrap_or("responding");
        let pulse_active = wanted_state == "visual_lost" && !reduced && has_any;
        if pulse_active && !self.pulse_active {
            self.wanted_pulse_start = Some(now);
        }
        if !pulse_active {
            self.wanted_pulse_start = None;
        }
        self.pulse_active = pulse_active;

        // 静息透明度（150ms 线性过渡）。
        let resting_target = if input.caption_visible || self.notice.is_some() {
            1.0
        } else {
            0.88
        };
        if (self.resting_opacity - resting_target).abs() > 0.001 {
            if reduced {
                self.resting_opacity = resting_target;
            } else {
                let step = (dt / 0.15) as f32;
                let diff = resting_target - self.resting_opacity;
                self.resting_opacity += diff.signum() * step.min(diff.abs());
            }
        }

        // 人员/芯片模型维护。
        self.sync_people(display_status.as_ref(), display_time, now, reduced);
        self.sync_chips(display_status.as_ref(), display_time, now, reduced);

        self.first_frame = false;
        self.build_frame(input, display_time, display_status, metrics, dt)
    }

    fn update_holds(&mut self, snapshot: &UpstreamStatus, audio_now: f64, audio_ids: &[String]) {
        let mut next = BTreeMap::new();
        for item in &snapshot.deployments {
            if !item.updated_at.is_finite() {
                continue;
            }
            let key = format!("{}:{}", item.unit, item.updated_at);
            let mut until = (item.updated_at + DEPLOYMENT_DURATION)
                .max(self.hold_until.get(&key).copied().unwrap_or(0.0));
            if !item.asset_id.is_empty() && audio_ids.iter().any(|id| id == &item.asset_id) {
                until = until.max(audio_now + DEPLOYMENT_CAPTION_TAIL);
            }
            if until >= audio_now {
                next.insert(key, until);
            }
        }
        self.hold_until = next;
    }

    fn tick_support_timers(&mut self, now: f64, reduced: bool) {
        if let Some(tween) = self.transition {
            if reduced || tween.done(now) {
                self.finish_support_transfer();
            }
        } else if self.notice.is_some() {
            if self.notice_hold_end.is_some_and(|end| now >= end) {
                self.transfer_support(now, reduced);
            }
        }
    }

    fn transfer_support(&mut self, now: f64, reduced: bool) {
        let Some(notice) = self.notice.clone() else {
            return;
        };
        self.settle_support(&notice);
        if reduced {
            self.finish_support_transfer();
        } else {
            self.transition = Some(Tween {
                start: now,
                from: 0.0,
                to: 1.0,
                duration: SIDE_EXIT_MS / 1000.0,
            });
        }
    }

    fn finish_support_transfer(&mut self) {
        self.major.dismiss();
        self.major_content = None;
        self.transition = None;
        self.notice = None;
        self.notice_hold_end = None;
        self.begin_support_notice();
        self.status.active = self.input_visible;
    }

    fn begin_support_notice(&mut self) {
        if self.notice.is_some() || self.queue.is_empty() {
            return;
        }
        self.notice = Some(self.queue.remove(0));
        self.major_content = self.notice.clone();
        self.notice_hold_end = self.last_wall.map(|now| now + SUPPORT_HOLD_SEC);
    }

    fn settle_support(&mut self, item: &Deployment) {
        if item.notice_only {
            return;
        }
        if let Some(old) = self
            .settled
            .iter()
            .find(|old| old.unit == item.unit && *old == item)
        {
            let _ = old;
            return;
        }
        self.settled.retain(|old| old.unit != item.unit);
        self.settled.push(item.clone());
    }

    fn transition_active(&self) -> bool {
        self.transition.is_some()
    }

    fn synchronize_support(
        &mut self,
        snapshot: &UpstreamStatus,
        input: Input,
        now: f64,
        reduced: bool,
    ) {
        // 计算可用部署项/支持项。
        let mut available: Vec<Deployment> = snapshot
            .deployments
            .iter()
            .filter(|item| {
                if !is_visible_support_unit(&item.unit)
                    || item.stage.is_empty()
                    || item.stage == "reported"
                    || !input_fact(item.updated_at, input.audio_now)
                {
                    return false;
                }
                let key = format!("{}:{}", item.unit, item.updated_at);
                let until = (item.updated_at + DEPLOYMENT_DURATION)
                    .max(self.hold_until.get(&key).copied().unwrap_or(0.0));
                input.audio_now <= until
            })
            .cloned()
            .collect();
        let rank = |item: &Deployment| match support_phase(&item.stage, &item.unit, &item.direction)
        {
            "on_scene" => 0,
            "incoming" | "deploying" => 1,
            "pending" => 2,
            "reported" => 3,
            "unavailable" => 4,
            "outbound_order" | "leaving" => 5,
            "withdrawn" => 6,
            _ => 99,
        };
        available.sort_by_key(rank);
        self.available_deployments = available.clone();

        let mut support = available.clone();
        for plan in &snapshot.deployment_plans {
            if is_visible_support_unit(&plan.unit)
                && input_fact(plan.updated_at, input.audio_now)
                && age_sec(plan.updated_at, input.audio_now) <= DEPLOYMENT_DURATION
                && plan.stage != "reported"
            {
                let mut item = plan.clone();
                item.notice_only = true;
                support.push(item);
            }
        }
        if let Some(notice) = &snapshot.deployment_notice {
            if is_visible_support_unit(&notice.unit)
                && notice.stage != "reported"
                && input_fact(notice.updated_at, input.audio_now)
                && age_sec(notice.updated_at, input.audio_now) <= DEPLOYMENT_DURATION
            {
                let mut item = notice.clone();
                item.notice_only = true;
                support.push(item);
            }
        }
        self.available_support = support.clone();

        self.settled.retain(|old| {
            self.available_deployments
                .iter()
                .any(|item| item.unit == old.unit)
        });
        self.queue.retain(|old| {
            support
                .iter()
                .any(|item| support_key(item) == support_key(old))
        });
        let mut seen = self.seen.clone();
        for item in &support {
            let signature = support_signature(item);
            let key = support_key(item);
            if seen.get(&key) == Some(&signature) {
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|notice| support_signature(notice) == signature)
                {
                    if self.notice.as_ref() != Some(item) {
                        self.notice = Some(item.clone());
                        self.major_content = Some(item.clone());
                    }
                } else if self.queue.iter().any(|old| support_key(old) == key) {
                    for old in self.queue.iter_mut() {
                        if support_key(old) == key {
                            *old = item.clone();
                        }
                    }
                } else {
                    self.settle_support(item);
                }
                continue;
            }
            seen.insert(key.clone(), signature);
            if age_sec(item.updated_at, input.audio_now) >= 2.0 {
                self.queue.retain(|old| support_key(old) != key);
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|notice| support_key(notice) == key)
                {
                    self.transition = None;
                    self.notice = None;
                    self.notice_hold_end = None;
                    self.major.dismiss();
                    self.major_content = None;
                }
                self.settle_support(item);
            } else if self
                .notice
                .as_ref()
                .is_some_and(|notice| support_key(notice) == key)
                && !self.transition_active()
            {
                self.notice = Some(item.clone());
                self.major_content = Some(item.clone());
                self.notice_hold_end = Some(now + SUPPORT_HOLD_SEC);
            } else {
                self.queue.retain(|old| support_key(old) != key);
                self.queue.push(item.clone());
            }
        }
        seen.retain(|key, _| support.iter().any(|item| &support_key(item) == key));
        self.seen = seen;
        if self.notice.as_ref().is_some_and(|notice| {
            !support
                .iter()
                .any(|item| support_key(item) == support_key(notice))
        }) {
            self.transition = None;
            self.notice = None;
            self.notice_hold_end = None;
            self.major_content = None;
        }
        if self.notice.is_none() && !self.queue.is_empty() {
            self.begin_support_notice();
        }
        let _ = reduced;
    }

    fn prepare_geometry(&mut self, snapshot: &UpstreamStatus, now: f64, reduced: bool) {
        let next = structure_keys(snapshot);
        let removed = self.structure.iter().any(|key| !next.contains(key));
        let added = next.iter().any(|key| !self.structure.contains(key));
        self.structure = next;
        if removed && !reduced {
            self.geometry_hold_until = now + GEOMETRY_HOLD_SEC;
        } else if added || reduced {
            self.geometry_hold_until = 0.0;
        }
    }

    fn sync_people(
        &mut self,
        status: Option<&UpstreamStatus>,
        display_time: f64,
        now: f64,
        reduced: bool,
    ) {
        let Some(status) = status else {
            self.people.clear();
            return;
        };
        let columns = appearance_columns(status, display_time);
        for existing in &mut self.people {
            if !columns
                .iter()
                .any(|column| column.column_key == existing.column_key)
            {
                if reduced {
                    existing.retiring = true;
                } else if !existing.retiring {
                    existing.retiring = true;
                    existing.retire_at = Some(now + DEPLOY_RETIRE_SEC);
                }
            }
        }
        let mut removed_subjects: Vec<String> = Vec::new();
        let mut kept_people = Vec::with_capacity(self.people.len());
        for person in self.people.drain(..) {
            if person.retiring && (reduced || person.retire_at.is_none_or(|at| now >= at)) {
                self.presences
                    .remove(&format!("person:{}", person.column_key));
                let subject = person.fact.subject_id.clone();
                self.presences
                    .retain(|key, _| !key.starts_with(&format!("garment:{subject}:")));
                self.motions
                    .retain(|key, _| !key.starts_with(&format!("clothing:{subject}:")));
                if !removed_subjects.contains(&subject) {
                    removed_subjects.push(subject);
                }
            } else {
                kept_people.push(person);
            }
        }
        self.people = kept_people;
        for subject in &removed_subjects {
            self.garment_y
                .retain(|key, _| !key.starts_with(&format!("garment:{subject}:")));
        }
        for (slot, column) in columns.iter().enumerate() {
            if let Some(existing) = self
                .people
                .iter_mut()
                .find(|person| person.column_key == column.column_key)
            {
                existing.fact = column.clone();
                existing.retiring = false;
                existing.retire_at = None;
                existing.active_slot = slot;
            } else {
                if self.people.len() >= 2 {
                    if let Some(index) = self.people.iter().rposition(|person| person.retiring) {
                        let removed = self.people.remove(index);
                        let subject = removed.fact.subject_id.clone();
                        self.presences
                            .remove(&format!("person:{}", removed.column_key));
                        self.presences
                            .retain(|key, _| !key.starts_with(&format!("garment:{subject}:")));
                        self.motions
                            .retain(|key, _| !key.starts_with(&format!("clothing:{subject}:")));
                        self.garment_y
                            .retain(|key, _| !key.starts_with(&format!("garment:{subject}:")));
                    }
                }
                self.people.push(PersonModel {
                    column_key: column.column_key.clone(),
                    fact: column.clone(),
                    retiring: false,
                    retire_at: None,
                    active_slot: slot,
                    x: Damped::default(),
                    y: Damped::default(),
                    w: Damped::default(),
                });
            }
        }
        // 按 active_slot 排序，退场的排在后面（保持退场项相对顺序）。
        self.people
            .sort_by_key(|person| (person.retiring, person.active_slot));
    }

    fn sync_chips(
        &mut self,
        status: Option<&UpstreamStatus>,
        display_time: f64,
        now: f64,
        reduced: bool,
    ) {
        let items = self.deployment_items(status, display_time);
        let wanted: Vec<String> = items.iter().map(|item| item.unit.clone()).collect();
        let mut newly_retiring = false;
        for chip in &mut self.chips {
            if !wanted.contains(&chip.unit) {
                if reduced {
                    chip.retiring = true;
                } else if !chip.retiring {
                    chip.retiring = true;
                    chip.retire_at = Some(now + DEPLOY_RETIRE_SEC);
                    newly_retiring = true;
                }
            }
        }
        if newly_retiring && !reduced {
            self.geometry_hold_until = now + GEOMETRY_HOLD_SEC;
        }
        let mut removed_units = Vec::new();
        self.chips.retain(|chip| {
            let remove = chip.retiring && (reduced || chip.retire_at.is_none_or(|at| now >= at));
            if remove {
                removed_units.push(chip.unit.clone());
            }
            !remove
        });
        for unit in removed_units {
            self.presences.remove(&format!("chip:{unit}"));
            self.motions.remove(&format!("deployment:{unit}"));
            self.text_colors.remove(&format!("chip-fill:{unit}"));
            self.text_colors.remove(&format!("chip-border:{unit}"));
        }
        for (position, item) in items.iter().enumerate() {
            let phase = support_phase(&item.stage, &item.unit, &item.direction).to_owned();
            if let Some(chip) = self.chips.iter_mut().find(|chip| chip.unit == item.unit) {
                if chip.prev_phase != "on_scene"
                    && phase == "on_scene"
                    && !chip.retiring
                    && !reduced
                {
                    chip.glow_start = Some(now);
                }
                chip.prev_phase = phase;
                chip.fact = item.clone();
                chip.retiring = false;
                chip.retire_at = None;
                chip.active_slot = position;
            } else {
                let glow_start = if phase == "on_scene" && !reduced {
                    Some(now)
                } else {
                    None
                };
                self.chips.push(ChipModel {
                    unit: item.unit.clone(),
                    fact: item.clone(),
                    retiring: false,
                    retire_at: None,
                    glow_start,
                    prev_phase: phase,
                    active_slot: position,
                    x: Damped::default(),
                    y: Damped::default(),
                    w: Damped::default(),
                });
            }
        }
        // QML syncDeploymentModel: 活动芯片移动到 activeSlot，退场的保持原槽位。
        self.chips
            .sort_by_key(|chip| (chip.retiring, chip.active_slot));
    }

    fn deployment_items(
        &self,
        status: Option<&UpstreamStatus>,
        _display_time: f64,
    ) -> Vec<Deployment> {
        let source = if self.status.exiting {
            self.retained_deployments.clone()
        } else {
            self.settled
                .iter()
                .filter(|item| {
                    self.available_deployments
                        .iter()
                        .any(|current| current.unit == item.unit)
                })
                .cloned()
                .collect()
        };
        let mut items = source;
        let order = |unit: &str| match unit {
            "空中单位" => 0,
            "战术单位" | "特警" | "国安局" => 1,
            "路障" => 3,
            _ => 2,
        };
        items.sort_by_key(|item| order(&item.unit));
        let _ = status;
        items
    }
}

fn structure_keys(status: &UpstreamStatus) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for (name, present) in [
        ("visual", status.visual.is_some()),
        ("search", status.search.is_some()),
        ("mobility", status.mobility.is_some()),
        ("location", status.location.is_some()),
        ("threat", status.threat.is_some()),
        ("majorEvent", status.deployment_notice.is_some()),
    ] {
        if present {
            keys.insert(name.to_owned());
        }
    }
    for person in &status.clothing {
        keys.insert(format!("person:{}", person.subject_id));
        for part in person.parts.keys() {
            keys.insert(format!("clothing:{}:{}", person.subject_id, part));
        }
    }
    for person in &status.people {
        keys.insert(format!("person:{}", person.subject_id));
    }
    for deployment in &status.deployments {
        keys.insert(format!("unit:{}", deployment.unit));
    }
    keys
}

impl Engine {
    fn build_frame(
        &mut self,
        input: Input,
        display_time: f64,
        displayed: Option<UpstreamStatus>,
        metrics: &dyn Metrics,
        dt: f64,
    ) -> Frame {
        let now = input.wall;
        let reduced = input.reduced_motion;
        if !self.status.shown && !self.major.shown && self.transition.is_none() {
            self.card_w.step(0.0, dt, reduced, false, true);
            self.card_h.step(0.0, dt, reduced, false, true);
            self.slot_h.step(0.0, dt, reduced, false, true);
            self.major_h.step(0.0, dt, reduced, false, true);
            self.last_bounds = None;
            return Frame {
                visible: false,
                elements: Vec::new(),
                bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
                card: None,
                banner: None,
            };
        }

        let empty = displayed.is_none();
        let empty_status = UpstreamStatus::default();
        let status = displayed.as_ref().unwrap_or(&empty_status);
        let columns = appearance_columns(status, display_time);
        let clothing_rows = clothing_rows(status, display_time);
        let clothing_count = clothing_row_count(&columns);
        let appearance = appearance_items(status, display_time);
        let location = location_for_display(status, display_time);
        let mobility = status.mobility.as_ref().filter(|mobility| {
            reported_at(mobility.updated_at, display_time)
                && (!mobility.description.is_empty() || !mobility.mode.is_empty())
        });
        let threat = status.threat.as_ref().filter(|threat| {
            !threat.label.is_empty() && reported_at(threat.updated_at, display_time)
        });
        let suspects = status.suspects.as_ref().filter(|suspects| {
            matches!(suspects.state.as_str(), "identified" | "multiple" | "split")
                && reported_at(suspects.updated_at, display_time)
        });
        let visual_obj = status.visual.as_ref().filter(|visual| {
            !visual.state.is_empty() && reported_at(visual.updated_at, display_time)
        });
        let search_obj = status.search.as_ref().filter(|search| {
            !search.state.is_empty() && reported_at(search.updated_at, display_time)
        });
        let wanted_style_obj = wanted_style_obj(status, display_time);
        let wanted_state = wanted_display_state(status, display_time);
        let stand_down = is_stand_down(status, display_time);
        let header = header_label(status, display_time);
        let primary_at = primary_status_updated_at(status, display_time);
        let merge = merge_search(status, display_time) && visual_obj.is_some();
        let search_detail_visible = search_obj.is_some() && visual_obj.is_some() && !merge;
        let search_detail = if search_detail_visible {
            search_label(status, display_time)
        } else {
            String::new()
        };
        let suspects_chip = show_suspects_chip(status, display_time);
        let suspects_chip_text = suspects_chip_text(suspects);
        let transition_progress = self.transition.map(|tween| tween.at(now)).unwrap_or(0.0);
        let transition_active = self.transition_active();
        let banner_content = self.major_content.clone();

        // ---------- 计测 ----------
        let meta_h = metrics.line_height(PX_META, Weight::Medium);
        let body_h = metrics.line_height(PX_BODY, Weight::Medium);
        let small_meta_h = metrics.line_height(SMALL_META, Weight::Medium);
        let headline_h = metrics.line_height(PX_HEADLINE, Weight::Medium);
        let fabric_band_height = (body_h + 2.0).ceil();
        let chip_height = (meta_h + 6.0).ceil();
        let small_badge_height = (small_meta_h + 4.0).ceil();
        let header_edge = if primary_at >= 0.0 {
            metrics
                .advance(
                    &format_age(primary_at, display_time),
                    PX_META,
                    Weight::Medium,
                )
                .ceil()
                .max(18.0)
        } else {
            18.0
        };

        let deployment_items = self.deployment_items(Some(status), display_time);
        let deployment_chip_natural_width = {
            let max_label = deployment_items
                .iter()
                .map(|item| metrics.advance(&stage_label(item), PX_META, Weight::Medium))
                .fold(0.0_f32, f32::max);
            max_label.ceil() + 33.0
        };
        let identity_header = identity_in_header(status, display_time);
        let show_support = !deployment_items.is_empty() || suspects_chip;

        // desiredStatusWidth
        let fact_columns = LABEL_COLUMN_WIDTH + GLYPH_COLUMN_WIDTH + 3.0 * FACT_GAP;
        let width_limit = NATIVE_MINIMAP_WIDTH;
        let mut values = vec![0.0_f32];
        if visual_obj.is_some() || search_obj.is_some() || wanted_style_obj.is_some() {
            let age_width = if primary_at >= 0.0 {
                metrics.advance(
                    &format_age(primary_at, display_time),
                    PX_META,
                    Weight::Medium,
                )
            } else {
                0.0
            };
            values.push(
                metrics.advance(&header, PX_HEADLINE, Weight::Medium)
                    + 14.0
                    + 2.0 * age_width.max(18.0),
            );
        }
        if let Some(mobility) = mobility {
            values.push(
                fact_columns + metrics.advance(&mobility_text(mobility), PX_BODY, Weight::Medium),
            );
        }
        if let Some(location) = &location {
            values.push(fact_columns + metrics.advance(&location.place, PX_BODY, Weight::Medium));
        }
        if !columns.is_empty() || threat.is_some() {
            let threat_width = threat
                .map(|threat| metrics.advance(&threat.label, PX_META, Weight::Medium) + 12.0)
                .unwrap_or(0.0);
            let identity_width = if identity_header {
                metrics.advance("身份已确认", SMALL_META, Weight::Medium) + 17.0
            } else {
                0.0
            };
            values.push(
                metrics.advance("警方掌握的外观", PX_META, Weight::Medium)
                    + 14.0
                    + 2.0 * (threat_width + identity_width).max(18.0),
            );
            if !columns.is_empty() {
                let widths: Vec<f32> = columns
                    .iter()
                    .map(|column| {
                        let subject = metrics.advance(
                            &appearance_subject_label(&column.person),
                            PX_META,
                            Weight::Medium,
                        );
                        let content = if column.rows.is_empty() {
                            metrics.advance(
                                &appearance_text(&column.person),
                                PX_BODY,
                                Weight::Medium,
                            )
                        } else {
                            column
                                .rows
                                .iter()
                                .map(|row| {
                                    metrics.advance(&row.description, PX_BODY, Weight::Medium)
                                })
                                .fold(0.0, f32::max)
                        };
                        subject.max(content)
                    })
                    .collect();
                let max_width = widths.iter().copied().fold(0.0, f32::max);
                values.push(
                    max_width * (widths.len().min(2) as f32)
                        + if widths.len() > 1 { 24.0 } else { 0.0 },
                );
            }
        }
        if !deployment_items.is_empty() {
            let chip_columns = deployment_items.len().min(2) as f32;
            values.push(chip_columns * deployment_chip_natural_width + (chip_columns - 1.0) * 6.0);
        }
        let desired_width = (width_limit
            .min((STATUS_MIN_WIDTH.min(width_limit)).max(
                values.iter().copied().fold(0.0, f32::max) + 2.0 * STATUS_HORIZONTAL_PADDING,
            )))
        .ceil();
        let inner_width = (desired_width - 2.0 * STATUS_HORIZONTAL_PADDING).max(0.0);

        // 内容高度估算（单行块固定高度）。
        let header_visible =
            visual_obj.is_some() || search_obj.is_some() || wanted_style_obj.is_some();
        let divider_visible = visual_obj.is_some()
            && !stand_down
            && (mobility.is_some()
                || location.is_some()
                || !columns.is_empty()
                || threat.is_some()
                || suspects_chip
                || !deployment_items.is_empty());
        let appearance_block_active = !columns.is_empty() || threat.is_some();
        let mobility_block_active = mobility.is_some() && !stand_down;
        let location_block_active = location.is_some() && !stand_down;
        let people_grid_height = if columns.is_empty() {
            0.0
        } else {
            let grid_columns = columns.len().min(2).max(1) as f32;
            let any_subject = columns
                .iter()
                .any(|column| !appearance_subject_label(&column.person).is_empty());
            let col_h = if clothing_count > 0 {
                (clothing_count as f32) * (fabric_band_height + 2.0) - 2.0
            } else {
                body_h.ceil()
            };
            let row_height = (if any_subject {
                meta_h.ceil() + 2.0
            } else {
                0.0
            }) + col_h;
            (columns.len() as f32 / grid_columns).ceil() * (row_height + 8.0) - 8.0
        };
        let support_chip_columns = deployment_items.len().min(2).max(1) as f32;
        let card_data = CardData {
            columns: &columns,
            clothing_rows: &clothing_rows,
            clothing_count,
            appearance: &appearance,
            location: location.as_ref(),
            mobility,
            threat,
            suspects,
            visual_obj,
            search_obj,
            wanted_style_obj,
            wanted_state,
            stand_down,
            header: &header,
            primary_at,
            merge,
            header_edge,
            header_visible,
            search_detail_visible,
            search_detail: &search_detail,
            divider_visible,
            mobility_block_active,
            location_block_active,
            appearance_block_active,
            show_support,
            suspects_chip,
            suspects_chip_text: &suspects_chip_text,
            deployment_items: &deployment_items,
            identity_header,
            desired_width,
            inner_width,
            meta_h,
            body_h,
            small_meta_h,
            headline_h,
            chip_height,
            small_badge_height,
            fabric_band_height,
            people_grid_height,
            support_chip_columns,
            motion_metrics: metrics,
            transition_active,
            transition_progress,
        };
        let content_h = content::content_height(&card_data, metrics);
        let target_card_h = if self.input_visible || self.status.shown {
            (content_h + 18.0).ceil().min(STATUS_MAX_HEIGHT)
        } else {
            0.0
        };
        let held = now < self.geometry_hold_until;
        let settle_hidden_w = !self.status.shown || self.status.progress == 0.0;
        self.card_w.step(
            desired_width,
            dt,
            reduced,
            held && desired_width < self.card_w.value,
            settle_hidden_w,
        );
        self.card_h.step(
            target_card_h,
            dt,
            reduced,
            held && target_card_h < self.card_h.value,
            settle_hidden_w,
        );
        let wrapper_width = self.card_w.value.min(NATIVE_MINIMAP_WIDTH);
        let wrapper_height = self.card_h.value;
        self.slot_h.step(
            if self.status.shown {
                wrapper_height
            } else {
                0.0
            },
            dt,
            reduced,
            false,
            !self.status.shown,
        );

        let major_nominal = (body_h + 12.0).ceil();
        let major_target = if self.major.shown || transition_active {
            major_nominal + 8.0
        } else {
            0.0
        };
        let settle_major = !self.status.shown || self.status.entering;
        self.major_h.step(
            major_target,
            dt,
            reduced,
            held && major_target < self.major_h.value,
            settle_major,
        );

        let mut elements = Vec::new();
        let mut card_rect = None;
        let mut banner_rect = None;
        let pulse = if self.pulse_active && !reduced {
            let elapsed = now - self.wanted_pulse_start.unwrap_or(now);
            let step = ((elapsed / 0.25).floor() as usize) % 4;
            [1.0_f32, 0.5, 0.0, 0.5][step]
        } else {
            1.0
        };

        if self.status.shown && !empty {
            let progress = self.status.progress;
            let card_w = reveal_width(wrapper_width, progress);
            let card_h = reveal_height(wrapper_height, progress);
            let card_x = 0.0_f32;
            let card_y = (wrapper_height - card_h) * 0.5;
            let card = Rect::new(card_x, card_y, card_w, card_h);
            card_rect = Some(card);
            let frame_stroke = {
                let rail = wanted_rail_tone(wanted_state, pulse);
                tint_alpha(rail, 0.62)
            };
            if card_w <= 2.1 && card_h <= 2.1 {
                elements.push(Element::Circle {
                    cx: card.x + card_w / 2.0,
                    cy: card.y + card_h / 2.0,
                    radius: card_w.min(card_h) / 2.0,
                    fill: Some(frame_stroke),
                    stroke: None,
                    alpha: 1.0,
                    start_angle: 0.0,
                    end_angle: std::f32::consts::TAU,
                });
            } else {
                elements.push(Element::RoundRect {
                    rect: card,
                    radius: 16.0,
                    fill: Some(C_PLATE_BG),
                    stroke: None,
                    dash: None,
                });
                elements.push(Element::PushClip(card));
                let content_rect = Rect::new(
                    card.x + STATUS_HORIZONTAL_PADDING,
                    card.y + 9.0,
                    inner_width,
                    (wrapper_height - 18.0).max(0.0),
                );
                self.build_status_content(
                    &mut elements,
                    content_rect,
                    status,
                    display_time,
                    now,
                    dt,
                    reduced,
                    &card_data,
                );
                elements.push(Element::PopClip);
                // 描边（通缉虚线与通缉色）。上游 HudCanvas 覆盖整张卡，
                // 在画布内部按 strokeWidth/2 内缩，由绘制层统一处理描边内缩。
                elements.push(Element::RoundRect {
                    rect: Rect::new(card.x, card.y, card_w, card_h),
                    radius: 16.0,
                    fill: None,
                    stroke: Some(Stroke {
                        color: frame_stroke,
                        width: 2.0,
                    }),
                    dash: if wanted_outline(wanted_state) {
                        Some((6.0, 4.0))
                    } else {
                        None
                    },
                });
            }
        }

        if self.major.shown {
            let nominal = major_nominal;
            let wrapper_w = wrapper_width;
            let y_base = self.slot_h.value;
            let wrapper_h = self.major_h.value;
            let progress = if transition_active {
                1.0 - transition_progress
            } else {
                self.major.progress
            };
            if let Some(content) = &banner_content {
                let height = reveal_height(nominal, progress);
                let width = reveal_width(wrapper_w, progress);
                let y = y_base + 8.0 + (nominal - height) * 0.5;
                let banner = Rect::new(0.0, y, width, height);
                banner_rect = Some(Rect::new(0.0, y_base, wrapper_w, wrapper_h));
                let frame_stroke = {
                    let rail = wanted_rail_tone(wanted_state, pulse);
                    tint_alpha(rail, 0.62)
                };
                elements.push(Element::RoundRect {
                    rect: banner,
                    radius: 2.0,
                    fill: Some(C_PLATE_BG),
                    stroke: Some(Stroke {
                        color: frame_stroke,
                        width: 1.0,
                    }),
                    dash: None,
                });
                if width > 4.0 && height > 4.0 {
                    elements.push(Element::PushClip(banner));
                    let row_rect = Rect::new(10.0, y, (wrapper_w - 20.0).max(0.0), nominal);
                    let glyph = stage_glyph(content);
                    let glyph_w = metrics.advance(glyph, PX_BODY, Weight::Medium);
                    let tag = if content.unit == "路障" {
                        "路障"
                    } else {
                        "支援"
                    };
                    let tag_w = metrics.advance(tag, SMALL_META, Weight::Medium);
                    let label = stage_label(content);
                    let label_rect = Rect::new(
                        10.0 + glyph_w + 7.0,
                        y + (nominal - body_h) * 0.5,
                        (row_rect.w - glyph_w - tag_w - 14.0).max(0.0),
                        body_h,
                    );
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            10.0,
                            y + (nominal - body_h) * 0.5,
                            glyph_w.max(1.0),
                            body_h,
                        ),
                        text: glyph.to_owned(),
                        size: PX_BODY,
                        weight: Weight::Medium,
                        color: C_INK_SECONDARY,
                        align: Align::Left,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(banner),
                    }));
                    elements.push(Element::Text(TextRun {
                        rect: label_rect,
                        text: elide(&label, label_rect.w, metrics, PX_BODY, Weight::Medium),
                        size: PX_BODY,
                        weight: Weight::Medium,
                        color: C_INK_PRIMARY,
                        align: Align::Center,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(banner),
                    }));
                    let tag_x = 10.0 + row_rect.w - tag_w;
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            tag_x,
                            y + (nominal - small_meta_h) * 0.5,
                            tag_w.max(1.0),
                            small_meta_h,
                        ),
                        text: tag.to_owned(),
                        size: SMALL_META,
                        weight: Weight::Medium,
                        color: C_INK_SECONDARY,
                        align: Align::Right,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(banner),
                    }));
                    let remain = (1.0 - age_sec(content.updated_at, display_time) / 2.0)
                        .clamp(0.0, 1.0) as f32;
                    let bar_w = banner.w * remain;
                    if bar_w > 0.0 {
                        elements.push(Element::Rect {
                            rect: Rect::new(banner.x, banner.bottom() - 2.0, bar_w, 2.0),
                            color: C_INK_SECONDARY.with_alpha(0.85),
                        });
                    }
                    elements.push(Element::PopClip);
                }
            }
        }

        let width = wrapper_width;
        let height = self.slot_h.value + self.major_h.value;
        let bounds = Rect::new(0.0, 0.0, width.max(0.0), height.max(0.0));
        self.last_bounds = Some(bounds);
        Frame {
            visible: !elements.is_empty(),
            elements,
            bounds,
            card: card_rect,
            banner: banner_rect,
        }
    }
}

pub(crate) fn reveal_height(full: f32, progress: f32) -> f32 {
    if full <= 0.0 {
        return 0.0;
    }
    let seed = 2.0_f32.min(full);
    let t = ((progress - 0.14) / 0.22).clamp(0.0, 1.0);
    seed + (full - seed) * (1.0 - (1.0 - t).powi(3))
}

pub(crate) fn reveal_width(full: f32, progress: f32) -> f32 {
    if full <= 0.0 {
        return 0.0;
    }
    let seed = 2.0_f32.min(full);
    let t = ((progress - 0.36) / 0.64).clamp(0.0, 1.0);
    let ease = if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - ((-2.0 * t + 2.0).powi(3)) / 2.0
    };
    seed + (full - seed) * ease
}

pub(crate) fn elide(
    text: &str,
    max_width: f32,
    metrics: &dyn Metrics,
    size: f32,
    weight: Weight,
) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if metrics.advance(text, size, weight) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "…";
    let ellipsis_w = metrics.advance(ellipsis, size, weight);
    let mut out = String::new();
    let mut width = 0.0;
    for character in text.chars() {
        let mut buffer = [0u8; 4];
        let piece = character.encode_utf8(&mut buffer);
        let advance = metrics.advance(piece, size, weight);
        if width + advance + ellipsis_w > max_width {
            break;
        }
        out.push(character);
        width += advance;
    }
    out.push_str(ellipsis);
    out
}

struct CardData<'a> {
    columns: &'a [AppearanceColumn],
    clothing_rows: &'a [ClothingRow],
    clothing_count: usize,
    appearance: &'a [Person],
    location: Option<&'a Location>,
    mobility: Option<&'a Mobility>,
    threat: Option<&'a super::model::Threat>,
    suspects: Option<&'a super::model::Suspects>,
    visual_obj: Option<&'a super::model::Vision>,
    search_obj: Option<&'a super::model::Search>,
    wanted_style_obj: Option<&'a super::model::WantedStyle>,
    wanted_state: &'a str,
    stand_down: bool,
    header: &'a str,
    primary_at: f64,
    merge: bool,
    header_edge: f32,
    header_visible: bool,
    search_detail_visible: bool,
    search_detail: &'a str,
    divider_visible: bool,
    mobility_block_active: bool,
    location_block_active: bool,
    appearance_block_active: bool,
    show_support: bool,
    suspects_chip: bool,
    suspects_chip_text: &'a str,
    deployment_items: &'a [Deployment],
    identity_header: bool,
    desired_width: f32,
    inner_width: f32,
    meta_h: f32,
    body_h: f32,
    small_meta_h: f32,
    headline_h: f32,
    chip_height: f32,
    small_badge_height: f32,
    fabric_band_height: f32,
    people_grid_height: f32,
    support_chip_columns: f32,
    motion_metrics: &'a dyn Metrics,
    transition_active: bool,
    transition_progress: f32,
}

#[cfg(test)]
mod tests {
    use super::super::model::{Deployment, Location, Vision};
    use super::*;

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

    fn input(wall: f64, audio_now: f64, reduced: bool) -> Input {
        Input {
            wall,
            audio_now,
            reduced_motion: reduced,
            caption_visible: false,
            has_video_area: true,
        }
    }

    fn visual_status(state: &str, updated_at: f64) -> UpstreamStatus {
        UpstreamStatus {
            visual: Some(Vision {
                state: state.to_owned(),
                detail: String::new(),
                updated_at,
                time_scope: "current".to_owned(),
            }),
            ..UpstreamStatus::default()
        }
    }

    fn texts(frame: &Frame) -> Vec<&str> {
        frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::Text(run) => Some(run.text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn empty_snapshot_renders_nothing() {
        let mut engine = Engine::default();
        let frame = engine.update(input(0.0, 0.0, false), None, &[], &FakeMetrics);
        assert!(!frame.visible);
        assert!(frame.elements.is_empty());
        assert_eq!(frame.bounds, Rect::new(0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn status_card_enters_reveals_and_exits_after_idle_timeout() {
        let mut engine = Engine::default();
        let status = visual_status("visual", 5.0);
        let opening = engine.update(input(0.0, 5.0, false), Some(&status), &[], &FakeMetrics);
        assert!(opening.visible);
        assert!(opening.bounds.w >= 260.0);
        assert!(opening.bounds.h > 0.0);

        let shown = engine.update(input(0.5, 5.0, false), Some(&status), &[], &FakeMetrics);
        assert!(shown.visible);
        assert!(shown.card.is_some());
        let plate = shown.elements.iter().any(|element| {
            matches!(
                element,
                Element::RoundRect {
                    fill: Some(fill),
                    ..
                } if *fill == C_PLATE_BG
            )
        });
        assert!(plate, "revealed card must draw its plate");
        assert!(
            texts(&shown).iter().any(|text| *text == "报告目视"),
            "上游标题用词：报告目视"
        );

        let exiting = engine.update(input(0.6, 35.0, false), Some(&status), &[], &FakeMetrics);
        assert!(exiting.visible, "exit animation keeps the last frame");
        let gone = engine.update(input(1.0, 35.0, false), Some(&status), &[], &FakeMetrics);
        assert!(!gone.visible);
        assert!(gone.elements.is_empty());
    }

    #[test]
    fn empty_snapshot_exits_with_last_content_instead_of_vanishing() {
        let mut engine = Engine::default();
        let status = visual_status("visual", 5.0);
        engine.update(input(0.0, 5.0, false), Some(&status), &[], &FakeMetrics);
        let shown = engine.update(input(0.5, 5.0, false), Some(&status), &[], &FakeMetrics);
        assert!(shown.visible);
        assert!(texts(&shown).iter().any(|text| *text == "报告目视"));

        // 上游：状态变为空后仍按 sideExitMs 淡出，内容保留到退场结束。
        let exiting = engine.update(input(0.6, 5.0, false), None, &[], &FakeMetrics);
        assert!(
            exiting.visible,
            "exit keeps the last content instead of vanishing"
        );
        assert!(texts(&exiting).iter().any(|text| *text == "报告目视"));

        let gone = engine.update(input(1.0, 5.0, false), None, &[], &FakeMetrics);
        assert!(!gone.visible);
        assert!(gone.elements.is_empty());
        assert!(engine.displayed.is_none());
    }

    #[test]
    fn reduced_motion_shows_and_hides_without_tweening() {
        let mut engine = Engine::default();
        let status = visual_status("visual", 5.0);
        let shown = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(shown.visible);
        assert!(shown.card.is_some_and(|card| card.w >= 260.0));
        let gone = engine.update(input(0.016, 35.0, true), Some(&status), &[], &FakeMetrics);
        assert!(!gone.visible);
    }

    #[test]
    fn fact_motion_reanimates_only_on_revision_change() {
        let mut engine = Engine::default();
        let (level, lift, highlight) = engine.fact_motion("visual", true, "a", 10.0, false);
        assert!((level - 0.45).abs() < 0.001);
        assert_eq!(lift, 2.0);
        assert!((highlight - 0.13).abs() < 0.001);

        let (mid_level, _, mid_highlight) = engine.fact_motion("visual", true, "a", 10.06, false);
        assert!(mid_level > 0.45 && mid_level < 1.0, "{mid_level}");
        assert!(mid_highlight > 0.0);

        let (settled, settled_lift, settled_highlight) =
            engine.fact_motion("visual", true, "a", 10.8, false);
        assert_eq!((settled, settled_lift, settled_highlight), (1.0, 0.0, 0.0));

        let (unavailable, _, _) = engine.fact_motion("visual", false, "", 11.0, false);
        assert_eq!(unavailable, 1.0);
        let (same_revision, _, same_highlight) =
            engine.fact_motion("visual", true, "a", 11.1, false);
        assert_eq!(same_revision, 1.0);
        assert_eq!(same_highlight, 0.0);

        let (changed, _, _) = engine.fact_motion("visual", true, "b", 12.0, false);
        assert!((changed - 0.45).abs() < 0.001);

        let reduced = engine.fact_motion("visual", true, "c", 13.0, true);
        assert_eq!(reduced, (1.0, 0.0, 0.0));
        let after_reduced = engine.fact_motion("visual", true, "c", 14.0, false);
        assert_eq!(after_reduced, (1.0, 0.0, 0.0));
    }

    #[test]
    fn fact_presence_enters_with_delay_and_lifts_out() {
        let mut presence = FactPresence::default();
        let (shown, level, lift) = presence.update(true, 10.0, false, 40.0);
        assert!(shown);
        assert_eq!((level, lift), (0.0, 4.0));
        let (_, level, lift) = presence.update(true, 10.03, false, 40.0);
        assert_eq!((level, lift), (0.0, 4.0));
        let (_, level, lift) = presence.update(true, 10.11, false, 40.0);
        assert!(level > 0.8 && level < 0.9, "{level}");
        assert!(lift > 0.0 && lift < 1.0, "{lift}");
        let (_, level, lift) = presence.update(true, 10.2, false, 40.0);
        assert_eq!((level, lift), (1.0, 0.0));

        let (shown, level, _) = presence.update(false, 10.2, false, 40.0);
        assert!(shown);
        assert_eq!(level, 1.0);
        let (shown, level, lift) = presence.update(false, 10.245, false, 40.0);
        assert!(shown);
        assert!(level > 0.0 && level < 1.0, "{level}");
        assert!(lift < 0.0, "exit lifts upward past zero: {lift}");
        let (shown, level, _) = presence.update(false, 10.3, false, 40.0);
        assert!(!shown);
        assert_eq!(level, 0.0);

        let (shown, level, lift) = presence.update(true, 20.0, true, 40.0);
        assert!(shown);
        assert_eq!((level, lift), (1.0, 0.0));
    }

    #[test]
    fn damped_scalar_snaps_first_then_approaches_target() {
        let mut damped = Damped::default();
        damped.step(10.0, 0.016, false, false, false);
        assert_eq!(damped.value, 10.0);
        damped.step(20.0, 0.016, false, false, false);
        assert!(
            damped.value > 10.0 && damped.value < 20.0,
            "{}",
            damped.value
        );
        let held = damped.value;
        damped.step(30.0, 0.016, false, true, false);
        assert_eq!(damped.value, held);
        damped.step(30.0, 0.016, true, false, false);
        assert_eq!(damped.value, 30.0);
    }

    #[test]
    fn reduced_motion_pages_long_location_text_instead_of_scrolling() {
        let mut engine = Engine::default();
        let mut status = visual_status("visual", 5.0);
        status.display_location = Some(Location {
            place: "旧码头".to_owned(),
            direction: String::new(),
            heading: String::new(),
            role: "reported".to_owned(),
            source: "officer".to_owned(),
            time_scope: "current".to_owned(),
            updated_at: 4.0,
            kind: "known".to_owned(),
        });
        status.deployment_location = Some(Location {
            place: "东区港口旧仓库北侧靠近铁路桥的第三个入口附近".to_owned(),
            direction: String::new(),
            heading: String::new(),
            role: "search_area".to_owned(),
            source: "officer".to_owned(),
            time_scope: "current".to_owned(),
            updated_at: 5.0,
            kind: "deployment".to_owned(),
        });
        let first = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        let page_text = |frame: &Frame| -> Option<String> {
            frame.elements.iter().find_map(|element| match element {
                Element::Text(run) if run.size == PX_BODY && run.clip.is_some() => {
                    Some(run.text.clone())
                }
                _ => None,
            })
        };
        let page0 = page_text(&first).expect("first page");
        assert_ne!(page0, status.deployment_location.as_ref().unwrap().place);
        let later = engine.update(input(5.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        let page1 = page_text(&later).expect("second page");
        assert_ne!(page1, page0, "page should advance on reduced-motion timer");
    }

    #[test]
    fn support_notice_shows_briefly_then_settles_into_chip() {
        let mut engine = Engine::default();
        let mut status = visual_status("visual", 5.0);
        status.deployments.push(Deployment {
            unit: "空中单位".to_owned(),
            stage: "en_route".to_owned(),
            label: String::new(),
            direction: String::new(),
            action: String::new(),
            additional: false,
            notice_only: false,
            asset_id: String::new(),
            updated_at: 5.0,
        });
        let opening = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(opening.visible);
        assert!(opening.banner.is_some(), "fresh unit notice shows banner");
        assert!(texts(&opening).iter().any(|text| *text == "空中单位在途"));
        assert!(engine.notice.is_some());

        let settled = engine.update(input(2.1, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(settled.visible);
        assert!(settled.banner.is_none(), "banner closes after hold");
        assert!(engine.notice.is_none());
        assert_eq!(engine.settled.len(), 1);
        assert!(engine.chips.len() == 1);
    }
}
