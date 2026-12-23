//! 上游状态卡的运行状态机：可见性、空闲退出、支援队列/横幅、几何阻尼、
//! 事实动效、位置滚动与矢量布局。

mod content;

use std::collections::{BTreeMap, BTreeSet};

use super::derived::*;
use super::model::{is_visible_support_unit, Deployment, Location, Mobility, UpstreamStatus};
use super::scene::{
    Align, Color, Element, InkKind, Metrics, Px, Rect, Stroke, TextRun, VAlign, Weight,
};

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
    /// 状态卡最大设计宽度（1080p 设计像素，仍受上游 300 上限约束）；
    /// 0 表示沿用上游默认 `NATIVE_MINIMAP_WIDTH`。位置预览用它让卡片随
    /// 预览框宽度重排，真实 HUD 不需要覆盖。
    pub width_limit: f32,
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
        // 上游 SidePresence / supportTransition 都是 Linear 进度，展开的缓动
        // 由 reveal_width / reveal_height 单独完成；这里不能叠加二次缓动。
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
            } else if self.motion.is_some_and(|motion| motion.to < 1.0) {
                // 退场到一半又重新激活：停掉退场，从当前进度倒回进入，
                // 不再等退场归零后从 0 重新长出来。
                if let Some(motion) = self.motion {
                    self.progress = motion.at(now).clamp(0.0, 1.0);
                }
                self.motion = (self.progress < 1.0).then(|| Tween {
                    start: now,
                    from: self.progress,
                    to: 1.0,
                    duration: (enter_ms * f64::from(1.0 - self.progress)) / 1000.0,
                });
            } else if self.progress < 1.0 && self.motion.is_none() {
                self.motion = Some(Tween {
                    start: now,
                    from: self.progress,
                    to: 1.0,
                    duration: (enter_ms * f64::from(1.0 - self.progress)) / 1000.0,
                });
            }
        } else if self.shown && self.motion.is_none_or(|motion| motion.to != 0.0) {
            self.motion = Some(Tween {
                start: now,
                from: self.progress,
                to: 0.0,
                duration: (exit_ms * f64::from(self.progress)) / 1000.0,
            });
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
    ready: bool,
    page_index: usize,
    page_since: f64,
}

pub(crate) struct Engine {
    status: Side,
    major: Side,
    major_content: Option<Deployment>,
    displayed: Option<UpstreamStatus>,
    retained_status_time: f64,
    fact_revisions: BTreeMap<String, String>,
    motions: BTreeMap<String, Motion>,
    presences: BTreeMap<String, FactPresence>,
    text_colors: BTreeMap<String, ColorFade>,
    card_w: Damped,
    card_h: Damped,
    slot_h: Damped,
    major_h: Damped,
    /// 放置位置在右半边时靠右展开；在右下/下半区时整卡镜像排布（同 2.2.5.9 的
    /// `statusAlignRight` / `statusMirrored`）。
    align_right: bool,
    mirrored: bool,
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
    tickers: BTreeMap<String, Ticker>,
    layout_settled: bool,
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
    /// 常驻的绘制指令缓冲：每帧 clear 后复用容量（`build_frame` 取出，
    /// 调用方用完经 `recycle_elements` 还回来），避免每帧重新分配 Vec。
    elements_spare: Vec<Element>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            status: Side::default(),
            major: Side::default(),
            major_content: None,
            displayed: None,
            retained_status_time: 0.0,
            fact_revisions: BTreeMap::new(),
            motions: BTreeMap::new(),
            presences: BTreeMap::new(),
            text_colors: BTreeMap::new(),
            card_w: Damped::default(),
            card_h: Damped::default(),
            slot_h: Damped::default(),
            major_h: Damped::default(),
            align_right: false,
            mirrored: false,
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
            tickers: BTreeMap::new(),
            layout_settled: true,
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
            elements_spare: Vec::new(),
        }
    }
}

impl Engine {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// 设置放置位置对应的排布方向：靠右时内容右对齐；右下/下半区时镜像。
    pub(crate) fn set_placement(&mut self, align_right: bool, mirrored: bool) {
        self.align_right = align_right;
        self.mirrored = mirrored;
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.status.shown || self.major.shown || self.transition.is_some()
    }

    /// 上游 `boardAssetIds`：当前看板芯片（settled/retained）和正在显示的
    /// 支援通报持有的确认音频 id。字幕条据此隐藏同一音频的确认字幕。
    pub(crate) fn board_asset_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for item in self.deployment_items(self.displayed.as_ref(), 0.0) {
            if !item.asset_id.is_empty() && !ids.contains(&item.asset_id) {
                ids.push(item.asset_id);
            }
        }
        if let Some(notice) = &self.notice {
            if !notice.asset_id.is_empty() && !ids.contains(&notice.asset_id) {
                ids.push(notice.asset_id.clone());
            }
        }
        ids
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

        // 空快照（上游 2.2.5.9）：显式清空立即收起状态卡/横幅并清掉呈现状态；
        // 非空快照只是事实过期或空闲时仍按 sideExitMs 正常退场并保留最后内容。
        let empty = snapshot.is_none_or(UpstreamStatus::is_empty);
        let mut visible = false;
        if empty {
            let active = self.displayed.is_some()
                || self.status.active
                || self.status.shown
                || self.major.active
                || self.major.shown
                || self.transition.is_some()
                || self.notice.is_some()
                || !self.settled.is_empty()
                || !self.queue.is_empty()
                || !self.hold_until.is_empty()
                || self.geometry_hold_until > 0.0
                || !self.tickers.is_empty()
                || !self.chips.is_empty()
                || !self.people.is_empty()
                || !self.garment_y.is_empty();
            if active {
                self.status.dismiss();
                self.major.dismiss();
                self.major_content = None;
                self.input_visible = false;
                self.notice = None;
                self.reset_presentation();
                self.settled.clear();
                self.queue.clear();
                self.seen.clear();
                self.hold_until.clear();
                self.geometry_hold_until = 0.0;
                self.transition = None;
                self.notice_hold_end = None;
                self.tickers.clear();
                self.chips.clear();
                self.people.clear();
                self.garment_y.clear();
            }
        } else {
            let snapshot = snapshot.expect("checked non-empty");

            // 支援单位的显示寿命（最短 20 秒；字幕播放时可延长）。
            // 上游 updateDeploymentHolds 与 showStatus 无关，即使卡片关闭也照算。
            self.update_holds(snapshot, input.audio_now, caption_audio_ids);

            if input.has_video_area {
                // 计时器：通知停留 2 秒后转入芯片，过渡 300ms 后收尾。
                self.tick_support_timers(now, reduced);

                // 计算支持项与队列状态。
                self.synchronize_support(snapshot, input, now, reduced);
            } else {
                // 上游 showStatus=false：synchronizeSupport 直接清空支援队列/通报，
                // supportHold/supportTransition 停止；状态卡按正常退场收起。
                self.notice = None;
                self.major_content = None;
                self.queue.clear();
                self.seen.clear();
                self.settled.clear();
                self.transition = None;
                self.notice_hold_end = None;
                self.tickers.clear();
            }

            // 状态卡可见性（上游 inputStatusVisible）。
            let available_units: Vec<String> = self
                .available_deployments
                .iter()
                .map(|item| unit_key(&item.unit).to_owned())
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
                            .any(|current| unit_key(&current.unit) == unit_key(&item.unit))
                    })
                    .cloned()
                    .collect();
                if next_retained != self.retained_deployments {
                    self.retained_deployments = next_retained;
                }
                if self.displayed.as_ref() != Some(snapshot) {
                    self.prepare_geometry(snapshot, now, reduced);
                    self.displayed = Some(snapshot.clone());
                }
            } else if self.displayed.is_some() && !self.status.shown {
                self.displayed = None;
                self.fact_revisions.clear();
                self.text_colors.clear();
            }
            if event.is_some() {
                self.major_content = event;
            }
        }
        if !empty {
            self.status.active = visible;
            self.major.active = self.notice.is_some();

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
            if self.status.retired && !self.input_visible {
                self.displayed = None;
                self.fact_revisions.clear();
                self.text_colors.clear();
            }
        }

        // 通缉脉冲。先把快照移出来，避免每帧克隆整份状态；下面几个步骤都只读它，
        // 帧构建完再放回去。
        let display_time = if self.status.exiting {
            self.retained_status_time
        } else {
            input.audio_now
        };
        let display_status = self.displayed.take();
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

        // 静息透明度：指数平滑（约 150ms 到位），起停柔和且不受帧率影响。
        let resting_target = if input.caption_visible || self.notice.is_some() {
            1.0
        } else {
            0.88
        };
        if (self.resting_opacity - resting_target).abs() > 0.001 {
            if reduced {
                self.resting_opacity = resting_target;
            } else {
                let diff = resting_target - self.resting_opacity;
                let factor = 1.0 - (-dt / 0.07).exp() as f32;
                self.resting_opacity += diff * factor;
                if (self.resting_opacity - resting_target).abs() < 0.001 {
                    self.resting_opacity = resting_target;
                }
            }
        }

        // 人员/芯片模型维护。
        self.sync_people(display_status.as_ref(), display_time, now, reduced);
        self.sync_chips(display_status.as_ref(), display_time, now, reduced);

        self.first_frame = false;
        let frame = self.build_frame(input, display_time, display_status.as_ref(), metrics, dt);
        self.displayed = display_status;
        frame
    }

    fn update_holds(&mut self, snapshot: &UpstreamStatus, audio_now: f64, audio_ids: &[String]) {
        let mut next = BTreeMap::new();
        for item in &snapshot.deployments {
            if !item.updated_at.is_finite() {
                continue;
            }
            let key = format!("{}:{}", unit_key(&item.unit), item.updated_at);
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
        } else if self.notice.is_some() && self.notice_hold_end.is_some_and(|end| now >= end) {
            self.transfer_support(now, reduced);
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
            .find(|old| unit_key(&old.unit) == unit_key(&item.unit) && *old == item)
        {
            let _ = old;
            return;
        }
        self.settled
            .retain(|old| unit_key(&old.unit) != unit_key(&item.unit));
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
                let key = format!("{}:{}", unit_key(&item.unit), item.updated_at);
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
                .any(|item| unit_key(&item.unit) == unit_key(&old.unit))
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
        let wanted: Vec<String> = items
            .iter()
            .map(|item| unit_key(&item.unit).to_owned())
            .collect();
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
            let key = unit_key(&item.unit).to_owned();
            let phase = support_phase(&item.stage, &item.unit, &item.direction).to_owned();
            if let Some(chip) = self.chips.iter_mut().find(|chip| chip.unit == key) {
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
                    unit: key,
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
                        .any(|current| unit_key(&current.unit) == unit_key(&item.unit))
                })
                .cloned()
                .collect()
        };
        let mut items = source;
        let order = |unit: &str| match unit_key(unit) {
            "air_unit" => 0,
            "tactical" | "swat" | "noose" => 1,
            "roadblock" => 3,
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
    /// 取常驻的绘制指令缓冲：保留容量，只清空上一帧的内容。
    fn take_elements(&mut self) -> Vec<Element> {
        let mut elements = std::mem::take(&mut self.elements_spare);
        elements.clear();
        elements
    }

    /// 把调用方用过的绘制指令缓冲还回引擎，下一帧直接复用它的容量。
    /// 只保留容量更大的一份；绘制顺序与结果不受影响。
    pub(crate) fn recycle_elements(&mut self, mut elements: Vec<Element>) {
        elements.clear();
        if elements.capacity() >= self.elements_spare.capacity() {
            self.elements_spare = elements;
        }
    }

    fn build_frame(
        &mut self,
        input: Input,
        display_time: f64,
        displayed: Option<&UpstreamStatus>,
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
        let status = displayed.unwrap_or(&empty_status);
        let columns = appearance_columns(status, display_time);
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
        let header_title = header_title(status, display_time);
        let badge_text = status_badge_text(status, display_time);
        let primary_at = primary_status_updated_at(status, display_time);
        let suspects_chip = show_suspects_chip(status, display_time);
        let transition_progress = self.transition.map(|tween| tween.at(now)).unwrap_or(0.0);
        let transition_active = self.transition_active();
        let banner_content = self.major_content.clone();

        // ---------- 计测 ----------
        let meta_h = content::raw_line_height(metrics, metrics.px(Px::Meta), Weight::Medium);

        let deployment_items = self.deployment_items(Some(status), display_time);
        let identity_header = identity_in_header(status, display_time);
        let show_support = !deployment_items.is_empty() || suspects_chip;
        let people_columns = if columns.len() >= 2 { 2 } else { 1 };
        let people_grid_height = content::people_grid_height(&columns, people_columns, metrics);
        let appearance_heading = appearance_heading_text(suspects);
        let heading_count = appearance_heading_count(suspects);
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
        let support_rule_visible = !deployment_items.is_empty()
            && !stand_down
            && (mobility_block_active
                || location_block_active
                || !columns.is_empty()
                || threat.is_some());

        // desiredStatusWidth（上游 2.2.5.9）
        // 上游固定取小地图宽度 300；预览传入更窄的框宽时收窄上限，让内容重排/裁剪。
        let width_limit = if input.width_limit > 0.0 {
            input.width_limit.min(NATIVE_MINIMAP_WIDTH)
        } else {
            NATIVE_MINIMAP_WIDTH
        };
        let mut values = vec![0.0_f32];
        if header_visible {
            let age_width = if primary_at >= 0.0 {
                metrics.advance(
                    &format_age(primary_at, display_time),
                    metrics.px(Px::Age),
                    Weight::Medium,
                )
            } else {
                0.0
            };
            let badge_width =
                metrics.advance(badge_text, metrics.px(Px::Age), Weight::DemiBold) + 12.0;
            values.push(
                metrics.advance(&header_title, metrics.px(Px::Headline), Weight::DemiBold)
                    * card_text_scale(metrics.px(Px::Headline))
                    + 16.0
                    + 2.0 * badge_width.max(age_width),
            );
        }
        if let Some(mobility) = mobility {
            values.push(
                CLUE_ICON_SIZE
                    + CLUE_GAP
                    + metrics.advance("载具", metrics.px(Px::Meta), Weight::Medium)
                    + CLUE_GAP
                    + metrics.advance(
                        &mobility_text(mobility),
                        metrics.px(Px::Body),
                        Weight::Medium,
                    ) * card_text_scale(metrics.px(Px::Body)),
            );
        }
        if let Some(location) = &location {
            values.push(
                CLUE_ICON_SIZE
                    + CLUE_GAP
                    + metrics.advance("已知位置", metrics.px(Px::Meta), Weight::Medium)
                    + CLUE_GAP
                    + metrics.advance(&location.place, metrics.px(Px::Body), Weight::Medium)
                        * card_text_scale(metrics.px(Px::Body)),
            );
        }
        if !columns.is_empty() || threat.is_some() {
            values.push(
                CLUE_ICON_SIZE
                    + CLUE_GAP
                    + metrics.advance(
                        &appearance_heading,
                        metrics.px(Px::Heading),
                        Weight::DemiBold,
                    )
                    + 8.0
                    + threat
                        .map(|threat| {
                            metrics.advance(
                                &threat_label(threat),
                                metrics.px(Px::Meta),
                                Weight::Medium,
                            ) + 8.0
                        })
                        .unwrap_or(0.0),
            );
            if !columns.is_empty() {
                let person_width = columns
                    .iter()
                    .map(|column| {
                        let title = metrics.advance(
                            &appearance_subject_label(&column.person),
                            metrics.px(Px::Heading),
                            Weight::DemiBold,
                        );
                        let text = CLUE_ICON_SIZE
                            + CLUE_GAP
                            + metrics.advance(
                                &appearance_text(&column.person),
                                metrics.px(Px::Body),
                                Weight::Medium,
                            ) * card_text_scale(metrics.px(Px::Body));
                        let rows = column
                            .rows
                            .iter()
                            .map(|row| {
                                CLUE_ICON_SIZE
                                    + CLUE_GAP
                                    + metrics.advance(
                                        &row.description,
                                        metrics.px(Px::Body),
                                        Weight::Medium,
                                    )
                            })
                            .fold(0.0, f32::max);
                        title.max(text).max(rows)
                    })
                    .fold(0.0, f32::max);
                values.push(
                    person_width * people_columns as f32 + (people_columns - 1) as f32 * 24.0,
                );
            }
        }
        if !deployment_items.is_empty() {
            let limit_slots = content::support_slots(
                &deployment_items,
                width_limit - 2.0 * STATUS_HORIZONTAL_PADDING,
                metrics,
            );
            if let Some(max_x) = limit_slots
                .iter()
                .map(|slot| slot.x + slot.w)
                .reduce(f32::max)
            {
                values.push(max_x);
            }
        }
        let desired_width = (width_limit
            .min((STATUS_MIN_WIDTH.min(width_limit)).max(
                values.iter().copied().fold(0.0, f32::max) + 2.0 * STATUS_HORIZONTAL_PADDING,
            )))
        .ceil();
        let inner_width = (desired_width - 2.0 * STATUS_HORIZONTAL_PADDING).max(0.0);
        let support_slots = content::support_slots(&deployment_items, inner_width, metrics);

        let card_data = CardData {
            columns: &columns,
            location: location.as_ref(),
            mobility,
            threat,
            suspects,
            wanted_state,
            stand_down,
            badge_text,
            header_title: &header_title,
            primary_at,
            header_visible,
            divider_visible,
            mobility_block_active,
            location_block_active,
            appearance_block_active,
            support_rule_visible,
            show_support,
            deployment_items: &deployment_items,
            identity_header,
            appearance_heading: &appearance_heading,
            heading_count,
            people_columns,
            desired_width,
            inner_width,
            people_grid_height,
            support_slots,
            transition_active,
            transition_progress,
            motion_metrics: metrics,
        };
        let content_h = content::content_height(&card_data, metrics);
        let target_card_h = if self.input_visible || self.status.shown {
            (content_h + 18.0).ceil().min(STATUS_MAX_HEIGHT)
        } else {
            0.0
        };
        let held = now < self.geometry_hold_until;
        let settle_hidden_w = !self.status.shown || self.status.progress == 0.0;
        // 上游 cardW/cardH 只在 `!shown || progress == 0` 时直接对齐终值；
        // 入场展开过程中（progress > 0）尺寸变化照常阻尼，保持平滑。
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
        let wrapper_width = self.card_w.value.min(width_limit);
        let wrapper_height = self.card_h.value;
        // 上游 statusSlotH：卡片展开中或下方没有其它仍在场的横幅时直接跟随
        // 卡片高度；横幅仍显示时再平滑收回，免得下面的字幕条跟着跳。
        let slot_target = if self.status.shown {
            wrapper_height
        } else {
            0.0
        };
        let slot_settle = (self.status.shown && self.status.progress > 0.0)
            || !self.major.shown
            || self.major.entering;
        if slot_settle {
            self.slot_h.snap(slot_target);
        } else {
            self.slot_h.step(slot_target, dt, reduced, false, false);
        }

        let major_row_h = SUPPORT_CHIP_HEIGHT.max(meta_h);
        let major_nominal = (major_row_h + 12.0).ceil();
        let major_target = if self.major.shown || transition_active {
            major_nominal + 8.0
        } else {
            0.0
        };
        let settle_major = !self.status.shown || self.status.entering || self.major.entering;
        self.major_h.step(
            major_target,
            dt,
            reduced,
            held && major_target < self.major_h.value,
            settle_major,
        );

        let mut elements = self.take_elements();
        let mut card_rect = None;
        let mut banner_rect = None;

        if self.status.shown && !empty {
            let progress = self.status.progress;
            let card_w = reveal_width(wrapper_width, progress);
            let card_h = reveal_height(wrapper_height, progress);
            let card_x = if self.align_right {
                (wrapper_width - card_w).max(0.0)
            } else {
                0.0
            };
            let card_y = (wrapper_height - card_h) * 0.5;
            let card = Rect::new(card_x, card_y, card_w, card_h);
            card_rect = Some(card);
            elements.push(Element::RoundRect {
                rect: card,
                radius: 0.0,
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
            let content_start = elements.len();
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
            let content_end = elements.len();
            if self.mirrored {
                mirror_elements(
                    &mut elements[content_start..content_end],
                    wrapper_width,
                    wrapper_height,
                );
            }
            elements.push(Element::PopClip);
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
                let banner_x = if self.align_right {
                    (wrapper_w - width).max(0.0)
                } else {
                    0.0
                };
                let banner = Rect::new(banner_x, y, width, height);
                banner_rect = Some(Rect::new(
                    if self.align_right {
                        (wrapper_w - width).max(0.0)
                    } else {
                        0.0
                    },
                    y_base,
                    width,
                    wrapper_h,
                ));
                elements.push(Element::RoundRect {
                    rect: banner,
                    radius: 0.0,
                    fill: Some(C_PLATE_BG),
                    stroke: None,
                    dash: None,
                });
                if width > 4.0 && height > 4.0 {
                    elements.push(Element::PushClip(banner));
                    let banner_content_start = elements.len();
                    let row_x = banner.x + STATUS_HORIZONTAL_PADDING;
                    let row_w = (wrapper_w - 2.0 * STATUS_HORIZONTAL_PADDING).max(0.0);
                    let row_h = major_row_h;
                    let row_y = banner.y + (banner.h - row_h) * 0.5;
                    let tone = stage_tone(content);
                    let label = stage_label(content);
                    let label_adv =
                        metrics.advance(&label, metrics.px(Px::Support), Weight::Medium);
                    let chip_w = (label_adv.ceil() + 31.0).min(row_w);
                    let chip_rect = Rect::new(
                        row_x,
                        row_y + (row_h - SUPPORT_CHIP_HEIGHT) * 0.5,
                        chip_w,
                        SUPPORT_CHIP_HEIGHT,
                    );
                    elements.push(Element::RoundRect {
                        rect: chip_rect,
                        radius: 3.0,
                        fill: Some(tone),
                        stroke: None,
                        dash: None,
                    });
                    let inner_w = (chip_rect.w - 10.0)
                        .max(0.0)
                        .min((label_adv.ceil() + 21.0).max(0.0));
                    let inner_x = chip_rect.x + (chip_rect.w - inner_w) * 0.5;
                    elements.push(Element::Image {
                        rect: Rect::new(
                            inner_x,
                            chip_rect.y + (SUPPORT_CHIP_HEIGHT - CLUE_ICON_SIZE) * 0.5,
                            CLUE_ICON_SIZE,
                            CLUE_ICON_SIZE,
                        ),
                        name: notice_glyph_name(content),
                        alpha: metrics.ink_alpha(InkKind::Prefix),
                    });
                    let label_rect = Rect::new(
                        inner_x + CLUE_ICON_SIZE + 4.0,
                        chip_rect.y,
                        (inner_w - CLUE_ICON_SIZE - 4.0).max(0.0),
                        SUPPORT_CHIP_HEIGHT,
                    );
                    elements.push(Element::Text(TextRun {
                        rect: label_rect,
                        text: elide(
                            &label,
                            label_rect.w,
                            metrics,
                            metrics.px(Px::Support),
                            Weight::Medium,
                        ),
                        size: content::card_font_size(metrics.px(Px::Support)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, C_WANTED_WHITE),
                        align: Align::Left,
                        valign: VAlign::Middle,
                        offset_x: 0.0,
                        clip: Some(chip_rect),
                    }));
                    let tag = if unit_key(&content.unit) == "roadblock" {
                        "路障"
                    } else {
                        "支援"
                    };
                    let tag_w = metrics.advance(tag, metrics.px(Px::Meta), Weight::Medium);
                    elements.push(Element::Text(TextRun {
                        rect: Rect::new(
                            row_x + row_w - tag_w,
                            row_y + (row_h - meta_h) * 0.5,
                            tag_w.max(1.0),
                            meta_h,
                        ),
                        text: tag.to_owned(),
                        size: content::card_font_size(metrics.px(Px::Meta)),
                        weight: Weight::Medium,
                        color: metrics.ink(InkKind::Prefix, C_INK_SECONDARY),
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
                            color: tone.with_alpha(0.85),
                        });
                    }
                    let banner_content_end = elements.len();
                    if self.mirrored {
                        mirror_elements(
                            &mut elements[banner_content_start..banner_content_end],
                            wrapper_w,
                            2.0 * banner.y + banner.h,
                        );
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

/// 把一块区域的绘制元素做上下+左右镜像（同 2.2.5.9 的 `statusMirrored`：
/// 右下/下半区放置时行序上下翻转、列方向从右到左）。坐标按 `x_axis - x - w`
/// 与 `y_axis - y - h` 翻转；文字只移动矩形并交换左右对齐，字形本身不翻转。
/// 把一帧绘制指令整体向下平移（上游警频字幕条下半区放置时贴面板底边）。
pub(crate) fn shift_elements_y(elements: &mut [Element], dy: f32) {
    if dy == 0.0 {
        return;
    }
    for element in elements {
        match element {
            Element::RoundRect { rect, .. }
            | Element::Rect { rect, .. }
            | Element::Image { rect, .. } => rect.y += dy,
            Element::Text(run) | Element::ShadowedText { run, .. } => {
                run.rect.y += dy;
                if let Some(clip) = run.clip.as_mut() {
                    clip.y += dy;
                }
            }
            Element::Polyline { points, .. } | Element::Polygon { points, .. } => {
                for point in points.iter_mut() {
                    point.1 += dy;
                }
            }
            Element::Circle { cy, .. } => *cy += dy,
            Element::PushClip(rect) => rect.y += dy,
            Element::PopClip => {}
        }
    }
}

fn mirror_elements(elements: &mut [Element], x_axis: f32, y_axis: f32) {
    let mirror = |rect: Rect| {
        Rect::new(
            x_axis - rect.x - rect.w,
            y_axis - rect.y - rect.h,
            rect.w,
            rect.h,
        )
    };
    for element in elements {
        match element {
            Element::RoundRect { rect, .. } | Element::Rect { rect, .. } => *rect = mirror(*rect),
            Element::Image { rect, .. } => *rect = mirror(*rect),
            Element::Text(run) | Element::ShadowedText { run, .. } => {
                run.rect = mirror(run.rect);
                if let Some(clip) = run.clip {
                    run.clip = Some(mirror(clip));
                }
                // 不滚动的文字保持可读：左右对齐跟着布局方向交换；正在滚动的
                // 长句保留原来的滚动方向，只移动它的显示区域。
                if run.offset_x == 0.0 {
                    run.align = match run.align {
                        Align::Left => Align::Right,
                        Align::Right => Align::Left,
                        Align::Center => Align::Center,
                    };
                }
            }
            Element::Polyline { points, .. } | Element::Polygon { points, .. } => {
                for point in points.iter_mut() {
                    point.0 = x_axis - point.0;
                    point.1 = y_axis - point.1;
                }
            }
            Element::Circle { cx, cy, .. } => {
                *cx = x_axis - *cx;
                *cy = y_axis - *cy;
            }
            Element::PushClip(rect) => *rect = mirror(*rect),
            Element::PopClip => {}
        }
    }
}

fn notice_glyph_name(item: &Deployment) -> &'static str {
    match support_phase(&item.stage, &item.unit, &item.direction) {
        "incoming" => "stage-incoming-glyph",
        "on_scene" => "stage-on-scene-glyph",
        "leaving" | "withdrawn" | "outbound_order" => "stage-leaving-glyph",
        "unavailable" => "stage-unavailable-glyph",
        "deploying" => "stage-deploying-glyph",
        _ => "stage-pending-glyph",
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
    location: Option<&'a Location>,
    mobility: Option<&'a Mobility>,
    threat: Option<&'a super::model::Threat>,
    suspects: Option<&'a super::model::Suspects>,
    wanted_state: &'a str,
    stand_down: bool,
    badge_text: &'a str,
    header_title: &'a str,
    primary_at: f64,
    header_visible: bool,
    divider_visible: bool,
    mobility_block_active: bool,
    location_block_active: bool,
    appearance_block_active: bool,
    support_rule_visible: bool,
    show_support: bool,
    deployment_items: &'a [Deployment],
    identity_header: bool,
    appearance_heading: &'a str,
    heading_count: bool,
    people_columns: usize,
    desired_width: f32,
    inner_width: f32,
    people_grid_height: f32,
    support_slots: Vec<content::SupportSlot>,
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
            width_limit: 0.0,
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
        // 进场首帧即按终值定下窗口尺寸，弹出只靠裁切展开，不再逐帧改窗口大小。
        assert_eq!(opening.bounds.w, shown.bounds.w);
        assert_eq!(opening.bounds.h, shown.bounds.h);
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
            texts(&shown).contains(&"目视追捕"),
            "上游标题用词：目视追捕"
        );

        let exiting = engine.update(input(0.6, 35.0, false), Some(&status), &[], &FakeMetrics);
        assert!(exiting.visible, "exit animation keeps the last frame");
        let gone = engine.update(input(1.0, 35.0, false), Some(&status), &[], &FakeMetrics);
        assert!(!gone.visible);
        assert!(gone.elements.is_empty());
    }

    #[test]
    fn empty_snapshot_retires_the_panel_immediately() {
        let mut engine = Engine::default();
        let status = visual_status("visual", 5.0);
        engine.update(input(0.0, 5.0, false), Some(&status), &[], &FakeMetrics);
        let shown = engine.update(input(0.5, 5.0, false), Some(&status), &[], &FakeMetrics);
        assert!(shown.visible);
        assert!(texts(&shown).contains(&"目视追捕"));

        // 上游 2.2.5.9：显式空快照立即 dismiss，不再保留最后内容淡出。
        let gone = engine.update(input(0.6, 5.0, false), None, &[], &FakeMetrics);
        assert!(!gone.visible);
        assert!(gone.elements.is_empty());
        assert!(engine.displayed.is_none());
        assert!(!engine.status.shown && !engine.status.active);
        assert!(!engine.major.shown && !engine.major.active);
        assert!(engine.major_content.is_none());
        assert!(engine.retained_deployments.is_empty());
        assert!(engine.tickers.is_empty() && engine.chips.is_empty());
        assert!(engine.people.is_empty());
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
    fn width_limit_narrows_the_status_card_for_the_preview_box() {
        let status = visual_status("visual", 5.0);
        let mut standard = Engine::default();
        let normal = standard.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(normal.bounds.w >= 260.0, "{}", normal.bounds.w);

        // 预览框比上游 260 最小宽度还窄时，卡片收到框宽并触发内容重排。
        let mut narrow = Engine::default();
        let constrained = narrow.update(
            Input {
                width_limit: 220.0,
                ..input(0.0, 5.0, true)
            },
            Some(&status),
            &[],
            &FakeMetrics,
        );
        assert!(constrained.visible);
        assert!(
            constrained.bounds.w <= 220.0 && constrained.bounds.w > 0.0,
            "{}",
            constrained.bounds.w
        );
        assert!(constrained.card.is_some_and(|card| card.w <= 220.0));

        // 框宽超过上游 300 上限时仍按 300 排版，和真实 HUD 一致。
        let mut wide = Engine::default();
        let capped = wide.update(
            Input {
                width_limit: 1920.0,
                ..input(0.0, 5.0, true)
            },
            Some(&status),
            &[],
            &FakeMetrics,
        );
        assert_eq!(capped.bounds.w, normal.bounds.w);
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
        let body_base = Px::Body.default_size();
        let body_size = body_base * (1.0 - 0.75 / body_base);
        let page_text = |frame: &Frame| -> Option<String> {
            frame.elements.iter().find_map(|element| match element {
                Element::Text(run) if (run.size - body_size).abs() < 0.01 && run.clip.is_some() => {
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
        assert!(texts(&opening).contains(&"空中单位在途"));
        assert!(engine.notice.is_some());

        let settled = engine.update(input(2.1, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(settled.visible);
        assert!(settled.banner.is_none(), "banner closes after hold");
        assert!(engine.notice.is_none());
        assert_eq!(engine.settled.len(), 1);
        assert!(engine.chips.len() == 1);
    }

    #[test]
    fn mirrored_placement_flips_the_card_rows_to_the_other_corner() {
        let status = visual_status("visual", 5.0);
        let plain =
            Engine::default().update(input(1.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        let mut flipped = Engine::default();
        flipped.set_placement(true, true);
        let mirror = flipped.update(input(1.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        let first_text = |frame: &Frame| {
            frame
                .elements
                .iter()
                .find_map(|element| match element {
                    Element::Text(run) => Some(run.clone()),
                    _ => None,
                })
                .expect("text run")
        };
        let a = first_text(&plain);
        let b = first_text(&mirror);
        assert_eq!(a.text, b.text);
        assert_ne!(a.rect.x, b.rect.x, "右对齐镜像后水平位置应换到另一侧");
        assert_ne!(a.rect.y, b.rect.y, "下半区镜像后行序应上下翻转");
        assert_eq!(a.rect.w, b.rect.w);
        assert_eq!(a.rect.h, b.rect.h);
    }

    #[test]
    fn board_asset_ids_track_displayed_support_and_clear_with_empty_snapshots() {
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
            asset_id: "asset-air".to_owned(),
            updated_at: 5.0,
        });
        // 通报横幅显示中。
        let _ = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert_eq!(engine.board_asset_ids(), vec!["asset-air".to_owned()]);
        // 横幅收成芯片后仍在屏。
        let _ = engine.update(input(2.1, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert_eq!(engine.board_asset_ids(), vec!["asset-air".to_owned()]);
        // 没有资产 id 的部署不参与隐藏。
        status.deployments[0].asset_id.clear();
        let _ = engine.update(input(2.2, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(engine.board_asset_ids().is_empty());
        // 空快照立即收起并清掉看板持有项。
        status.deployments[0].asset_id = "asset-air".to_owned();
        let _ = engine.update(input(2.3, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert_eq!(engine.board_asset_ids(), vec!["asset-air".to_owned()]);
        let _ = engine.update(input(2.4, 5.0, true), None, &[], &FakeMetrics);
        assert!(engine.board_asset_ids().is_empty());
    }

    #[test]
    fn card_disable_flag_hides_status_and_clears_support() {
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
            asset_id: "asset-air".to_owned(),
            updated_at: 5.0,
        });
        let opening = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(opening.visible);
        assert!(engine.notice.is_some());
        assert_eq!(engine.board_asset_ids(), vec!["asset-air".to_owned()]);

        // 上游 inputStatusVisible 第一关：showStatus / 频道可见性关闭时
        // 状态卡不显示，synchronizeSupport 清空支援队列与通报。
        let disabled = Input {
            has_video_area: false,
            ..input(1.0, 5.0, true)
        };
        let hidden = engine.update(disabled, Some(&status), &[], &FakeMetrics);
        assert!(!hidden.visible);
        assert!(engine.notice.is_none());
        assert!(engine.settled.is_empty());
        assert!(engine.queue.is_empty());
        assert!(engine.board_asset_ids().is_empty());

        // 重新打开后同一份快照仍在寿命内，卡片直接回来。
        let shown = engine.update(input(1.1, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(shown.visible);
        assert!(engine.notice.is_some());
    }

    #[test]
    fn empty_snapshot_clears_hold_table_even_when_nothing_is_visible() {
        let mut engine = Engine::default();
        let mut status = UpstreamStatus::default();
        status.deployments.push(Deployment {
            unit: "空中单位".to_owned(),
            stage: "reported".to_owned(),
            label: String::new(),
            direction: String::new(),
            action: String::new(),
            additional: false,
            notice_only: false,
            asset_id: "asset-air".to_owned(),
            updated_at: 5.0,
        });
        let opening = engine.update(input(0.0, 5.0, true), Some(&status), &[], &FakeMetrics);
        assert!(!opening.visible);
        assert!(engine.displayed.is_none());
        assert!(
            !engine.hold_until.is_empty(),
            "raw deployment still fills the hold table"
        );

        let _ = engine.update(input(0.5, 5.0, true), None, &[], &FakeMetrics);
        assert!(engine.hold_until.is_empty());
        assert_eq!(engine.geometry_hold_until, 0.0);
    }
    use crate::police_status::upstream::{preview_status, UpstreamLook};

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
    fn appearance_settings_override_upstream_status_sizes_and_inks() {
        let mut engine = Engine::default();
        let status = preview_status();
        let look = UpstreamLook {
            headline: 40.0,
            heading: 24.0,
            body: 30.0,
            support: 20.0,
            meta: 20.0,
            age: 20.0,
            prefix_color: Some([255, 0, 0]),
            prefix_opacity: 0.5,
            body_color: Some([0, 255, 0]),
            body_opacity: 0.25,
            ..UpstreamLook::default()
        };
        let metrics = LookMetrics(look);
        let frame = engine.update(input(1.0, 5.0, true), Some(&status), &[], &metrics);
        let runs: Vec<&TextRun> = frame
            .elements
            .iter()
            .filter_map(|element| match element {
                Element::Text(run) => Some(run),
                _ => None,
            })
            .collect();
        let title = runs
            .iter()
            .find(|run| run.size > 30.0 && run.text.contains("追"))
            .expect("header title");
        // PX_HEADLINE=20 的 card_text_scale 是 1-0.75/20；换成 40 后由 40 派生。
        assert!((title.size - (40.0 - 0.75)).abs() < 0.01, "{}", title.size);
        assert_eq!(
            [title.color.r, title.color.g, title.color.b],
            [1.0, 0.0, 0.0]
        );
        // 入场/静息透明度之外再乘前缀 50%。
        assert!(
            title.color.a <= 0.5 + 1e-3 && title.color.a >= 0.4,
            "{}",
            title.color.a
        );

        let body = runs
            .iter()
            .find(|run| run.size > 25.0 && run.size < 30.0)
            .expect("body run sized from text_size");
        assert!((body.size - (30.0 - 0.75)).abs() < 0.01, "{}", body.size);
        assert_eq!([body.color.r, body.color.g, body.color.b], [0.0, 1.0, 0.0]);
        assert!(
            body.color.a <= 0.25 + 1e-3 && body.color.a >= 0.2,
            "{}",
            body.color.a
        );

        let label = runs
            .iter()
            .find(|run| run.text.contains("载具") || run.text.contains("已知位置"))
            .expect("meta label");
        assert!((label.size - (20.0 - 0.75)).abs() < 0.01, "{}", label.size);
        assert_eq!(
            [label.color.r, label.color.g, label.color.b],
            [1.0, 0.0, 0.0]
        );
    }
}
