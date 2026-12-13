use super::{
    alpha::{InlineLine, Surface, LEFT, MIDDLE, RIGHT, SINGLE, WRAP},
    lyrics_view, record, Display, Hud, LiveControls, Settings,
};
use crate::{
    hotkey::{KeyPress, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    police_feed::{complete_rows, FeedEntry},
    police_status::{card_review_window, CardField, CardFieldKind, CardLine, CardSubject},
    radio::{Caption, Channel, PoliceCard},
    runtime_status::{HudStatus, Report},
    Channels, LyricsMode, PoliceFeedMode, Result,
};
use std::{
    ffi::c_void,
    fs,
    mem::zeroed,
    path::Path,
    process::Command,
    ptr::null,
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{ClientToScreen, HDC},
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("HearClearCaptionOverlay");
const WHITE: [u8; 3] = Module::Dialogue.default_inks()[1];
const ORIGINAL: [u8; 3] = [208, 212, 215];
const AMBER: [u8; 3] = Module::PoliceRadio.default_inks()[0];
const POLICE_SCROLL_DURATION: Duration = Duration::from_millis(260);

fn place(
    module: Module,
    [x, y, width, height]: [i32; 4],
    settings: &Settings,
    layout: Option<&HudLayout>,
) -> HudPanel {
    let mut panel = HudPanel::place(module, [width, height], settings, layout);
    panel.bounds[0] += x;
    panel.bounds[1] += y;
    panel
}

fn compose_panels(
    bounds: [i32; 4],
    settings: &Settings,
    layout: Option<&HudLayout>,
    active: [bool; Module::ALL.len()],
    alert: Option<HudPanel>,
) -> [Option<HudPanel>; Module::ALL.len()] {
    let [x, y, width, height] = bounds;
    let mut obstacles = Vec::with_capacity(7);
    // Reserve the game's usual subtitle band. HearClear has no live geometry for it.
    obstacles.push([
        x + width / 10,
        y + height * 76 / 100,
        width * 8 / 10,
        height * 10 / 100,
    ]);
    obstacles.extend(alert.map(|panel| panel.bounds));
    let mut result = Module::ALL.map(|module| {
        let block = settings.subtitle_styles.blocks.get(module);
        let imported = layout.is_some()
            && (module != Module::Lyrics
                || settings.subtitle_styles.lyrics_position == crate::LyricsPosition::FollowLayout);
        (imported || block.position.is_some()).then(|| place(module, bounds, settings, layout))
    });
    let mut pinned = [false; Module::ALL.len()];
    for (i, panel) in result.iter_mut().enumerate() {
        if active[i] {
            if let Some(panel) = panel {
                pinned[i] = true;
                obstacles.push(panel.bounds);
            }
        } else {
            *panel = None;
        }
    }
    // Preserve the broadcast anchor, then place the detail card and dialogue.
    // Lyrics yield to readable speech if the same portion of the screen is needed.
    for index in [3, 4, 0, 2, 1] {
        if !active[index] || pinned[index] {
            continue;
        }
        let module = Module::ALL[index];
        let base = place(module, bounds, settings, layout);
        let available = base.avoid_vertical(bounds, &obstacles).or_else(|| {
            let minimum = if module == Module::PoliceStatus { 6 } else { 3 };
            let [_, _, _, height] = base.bounds;
            let mut compact = base;
            compact.bounds[3] = (base.font_size * minimum).min(height);
            if base.top_inset.is_none() {
                compact.bounds[1] += height - compact.bounds[3];
            }
            compact.avoid_vertical(bounds, &obstacles)
        });
        result[index] = available.or_else(|| (module != Module::Lyrics).then_some(base));
        if let Some(panel) = result[index] {
            obstacles.push(panel.bounds);
        }
    }
    result
}

fn alert_panel(bounds: [i32; 4], settings: &Settings) -> HudPanel {
    let [x, y, width, height] = bounds;
    let mut panel = place(Module::PoliceStatus, bounds, settings, None);
    let banner_width = (width / 3).max(1);
    let banner_height = (panel.font_size * 4).clamp(1, height.max(1));
    panel.bounds = [
        x + (width - banner_width) / 2,
        y + height / 22,
        banner_width,
        banner_height,
    ];
    panel.top_inset = Some(0);
    panel
}

struct CaptionWindow {
    hwnd: HWND,
    surface: Option<Surface>,
    caption: Option<Caption>,
    companion: Option<Caption>,
    police_broadcasts: Vec<FeedEntry>,
    broadcast_slide: Option<BroadcastSlide>,
    broadcast_heights: Vec<i32>,
    broadcast_parts: Vec<(String, usize)>,
    broadcast_pages: Vec<usize>,
    broadcast_paginated: bool,
    card: Option<PoliceCard>,
    card_since: Option<Instant>,
    /// 整卡第一次出现的时刻（需求 §8：首次出现 → 整卡淡入）。
    card_first_shown: Option<Instant>,
    /// 上一帧画过的行（指纹、文字、纵坐标）。事实被删除时用它在原位淡出。
    last_rows: Vec<(u64, String, i32)>,
    /// 正在淡出的已删除行（文字、纵坐标、出现时刻）。
    ghost_rows: Vec<(String, i32, Instant)>,
    /// 每个文字片段指纹第一次出现的时刻；用于局部淡入/高亮，卡片清空时一并清掉。
    line_since: std::collections::HashMap<u64, Instant>,
    /// 上一帧目标的卡片高度，以及高度开始变化时的「原高度 + 时刻」。
    card_height: Option<i32>,
    card_size_from: Option<(i32, Instant)>,
    card_page: usize,
    card_pages: usize,
    /// 卡片输入消失后，退出淡出动画的起始时刻。
    card_exit_started: Option<Instant>,
    panel: Option<HudPanel>,
    visible: bool,
}

#[derive(Clone, Copy)]
struct BroadcastSlide {
    started: Instant,
    /// The newest line grows up from the bottom edge.
    grow_newest: bool,
    /// A departed line keeps this much space, then the rows above settle into it.
    leave: Option<(usize, i32)>,
}

type PanelLayout = [Option<HudPanel>; Module::ALL.len()];

#[derive(PartialEq, Eq)]
struct LayoutInputs {
    viewport: [i32; 4],
    visible: [bool; Module::ALL.len()],
    alert: Option<HudPanel>,
}

impl CaptionWindow {
    fn create(module: HMODULE) -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                CLASS,
                w!("HearClear 字幕"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                0,
                0,
                module,
                null::<c_void>(),
            )
        };
        if hwnd == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self {
            hwnd,
            surface: None,
            caption: None,
            companion: None,
            police_broadcasts: Vec::new(),
            broadcast_slide: None,
            broadcast_heights: Vec::new(),
            broadcast_parts: Vec::new(),
            broadcast_pages: Vec::new(),
            broadcast_paginated: false,
            card: None,
            card_since: None,
            card_first_shown: None,
            last_rows: Vec::new(),
            ghost_rows: Vec::new(),
            line_since: std::collections::HashMap::new(),
            card_height: None,
            card_size_from: None,
            card_page: 0,
            card_pages: 1,
            card_exit_started: None,
            panel: None,
            visible: false,
        })
    }

    fn render(
        &mut self,
        panel: Option<HudPanel>,
        font_family: &str,
        dirty: bool,
        draw: impl FnOnce(&mut Surface, HudPanel),
    ) {
        self.render_content(panel, font_family, dirty, |_, panel| panel.bounds[3], draw);
    }

    fn render_content(
        &mut self,
        panel: Option<HudPanel>,
        font_family: &str,
        dirty: bool,
        measure: impl FnOnce(&mut Surface, HudPanel) -> i32,
        draw: impl FnOnce(&mut Surface, HudPanel),
    ) {
        let Some(panel) =
            panel.filter(|panel| panel.paint.prefix.opacity != 0 || panel.paint.body.opacity != 0)
        else {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        };
        if self.panel == Some(panel)
            && self.visible
            && !dirty
            && self
                .surface
                .as_ref()
                .is_some_and(|surface| surface.font_family() == font_family)
        {
            return;
        }
        let width = panel.bounds[2];
        if self
            .surface
            .as_ref()
            .is_none_or(|surface| surface.size()[0] != width)
        {
            let Ok(surface) = Surface::new(width, 1) else {
                return;
            };
            self.surface = Some(surface);
        }
        let Some(surface) = &mut self.surface else {
            return;
        };
        surface.set_font_family(font_family);
        surface.set_letter_spacing(panel.letter_spacing);
        let mut fitted = panel;
        fitted.fit_content(measure(surface, panel));
        let [x, y, width, height] = fitted.bounds;
        if self
            .surface
            .as_ref()
            .is_none_or(|surface| surface.size() != [width, height])
        {
            let Ok(surface) = Surface::new(width, height) else {
                return;
            };
            self.surface = Some(surface);
        }
        if let Some(surface) = &mut self.surface {
            surface.set_font_family(font_family);
            surface.set_letter_spacing(fitted.letter_spacing);
            surface.clear();
            draw(surface, fitted);
            if surface.present(self.hwnd, x, y) {
                if !self.visible {
                    unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                }
                self.panel = Some(panel);
                self.visible = true;
            }
        }
    }

    fn caption(
        &mut self,
        caption: Option<Caption>,
        companion: Option<Caption>,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        kind: Module,
    ) {
        let changed = self.caption != caption
            || self.companion != companion
            || !self.police_broadcasts.is_empty();
        self.police_broadcasts.clear();
        self.broadcast_slide = None;
        let panel = panel.filter(|_| caption.is_some() || companion.is_some());
        self.render_content(
            panel,
            font_family,
            changed || modified,
            |surface, style| {
                if kind == Module::PoliceRadio {
                    return caption.as_ref().map_or(0, |caption| {
                        let edge = caption_edge(style.font_size);
                        BroadcastRow::measure(surface, caption, display, style).height()
                            + edge
                            + style.top_inset.unwrap_or(edge).max(3)
                    });
                }
                let lines = [companion.as_ref(), caption.as_ref()];
                let rows: i32 = lines
                    .into_iter()
                    .flatten()
                    .map(|caption| {
                        DialogueRows::measure(surface, caption, display, kind, style).height()
                    })
                    .sum();
                let edge = caption_edge(style.font_size);
                rows + edge
                    + style.top_inset.unwrap_or(edge).max(3)
                    + if companion.is_some() && caption.is_some() {
                        edge
                    } else {
                        0
                    }
            },
            |surface, style| {
                if let (Some(caption), Some(companion)) = (&caption, &companion) {
                    draw_dialogue_pair(surface, style, caption, companion, display, kind);
                } else if let Some(caption) = caption.as_ref().or(companion.as_ref()) {
                    draw_caption(surface, style, caption, display, kind);
                }
            },
        );
        if changed {
            self.caption = caption;
            self.companion = companion;
        }
    }

    fn broadcasts(
        &mut self,
        broadcasts: Vec<FeedEntry>,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        animate: bool,
        now: Instant,
    ) {
        let changed = self.caption.take().is_some() || self.police_broadcasts != broadcasts;
        let was_animating = self.broadcast_slide.is_some();
        let newest_arrived = match (broadcasts.first(), self.police_broadcasts.first()) {
            (Some(incoming), Some(old)) => incoming.broadcast.started_at > old.broadcast.started_at,
            (Some(_), None) => true,
            _ => false,
        };
        let leave = removed_broadcast(&self.police_broadcasts, &broadcasts).and_then(|index| {
            self.broadcast_heights
                .get(index)
                .copied()
                .filter(|height| *height > 0)
                .map(|height| (index, height))
        });
        if !animate || broadcasts.is_empty() || panel.is_none() {
            self.broadcast_slide = None;
        } else if newest_arrived || leave.is_some() {
            self.broadcast_slide = Some(BroadcastSlide {
                started: now,
                grow_newest: newest_arrived,
                leave,
            });
        }
        let mut grow = 1.0;
        let mut leave_gap = None;
        if let Some(slide) = self.broadcast_slide {
            let elapsed = now.saturating_duration_since(slide.started);
            if elapsed >= POLICE_SCROLL_DURATION {
                self.broadcast_slide = None;
            } else {
                let time = elapsed.as_secs_f64() / POLICE_SCROLL_DURATION.as_secs_f64();
                let settled = 1.0 - (1.0 - time).powi(3);
                grow = if slide.grow_newest { settled } else { 1.0 };
                leave_gap = slide.leave.map(|(index, height)| {
                    (index, (f64::from(height) * (1.0 - settled)).round() as i32)
                });
            }
        }
        // A message that had to be split shares its reading time across its
        // pages, so a long line is not rushed by a fixed interval. The split is
        // matched by audio id, so a new line cannot inherit an old line's pages.
        let pages: Vec<_> = broadcasts
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let id = &entry.broadcast.caption.audio_id;
                let parts = self
                    .broadcast_parts
                    .get(index)
                    .filter(|(known, _)| known == id)
                    .map_or(1, |(_, parts)| (*parts).max(1));
                let reading = crate::police_feed::reading_seconds(&entry.broadcast.caption);
                let page_ms = crate::police_feed::page_seconds(reading, parts) * 1000.0;
                let elapsed = now.saturating_duration_since(entry.arrived_at).as_millis() as f64;
                (elapsed / page_ms) as usize
            })
            .collect();
        let mut paginated = self.broadcast_paginated;
        let advance = paginated && pages != self.broadcast_pages;
        let mut drawn_heights = Vec::new();
        let mut drawn_parts = Vec::new();
        self.render_content(
            panel.filter(|_| !broadcasts.is_empty()),
            font_family,
            changed || modified || was_animating || self.broadcast_slide.is_some() || advance,
            // 面板高度是布局给的定额，能显示几行由它说了算——于是「设置 6 条」
            // 常常只画得出 4 条。这里按内容量体，窗口跟着行数长高（行数调用侧
            // 已按设置截断）。
            |surface, style| {
                let rows: Vec<&Caption> = broadcasts
                    .iter()
                    .map(|entry| &entry.broadcast.caption)
                    .collect();
                style.bounds[3].max(broadcast_stack_height(surface, style, &rows, display))
            },
            |surface, style| {
                let lines = broadcasts
                    .iter()
                    .zip(pages.iter().copied())
                    .map(|(entry, page)| {
                        let age = now.saturating_duration_since(entry.arrived_at).as_secs();
                        (
                            &entry.broadcast.caption,
                            page,
                            age.min(u32::MAX as u64) as u32,
                        )
                    });
                let (paged, heights, parts) =
                    draw_broadcasts(surface, style, lines, display, grow, leave_gap);
                paginated = paged;
                drawn_heights = heights;
                drawn_parts = parts;
            },
        );
        if !drawn_heights.is_empty() {
            self.broadcast_heights = drawn_heights;
        }
        if !drawn_parts.is_empty() {
            self.broadcast_parts = drawn_parts;
        }
        self.broadcast_pages = pages;
        self.broadcast_paginated = paginated && !broadcasts.is_empty() && panel.is_some();
        if changed {
            self.police_broadcasts = broadcasts;
        }
    }

    fn card(
        &mut self,
        card: Option<PoliceCard>,
        panel: Option<HudPanel>,
        font_family: &str,
        now: Instant,
        review_window: Duration,
    ) {
        // 退出动画：卡片输入消失后不立刻藏窗口，先用上一帧快照继续显示，
        // 整体透明度线性降到 0，再隐藏。上游 PoliceChannelOverlay 的退出也是
        // 这么走的（保留最后一帧 + 渐隐），这里对齐它的观感。
        // 此时调用方已经把 card_panel 置空，所以面板取上一帧记住的 self.panel。
        if card.is_none() {
            if let Some(previous) = self.card.clone() {
                let started = *self.card_exit_started.get_or_insert(now);
                let elapsed = now.saturating_duration_since(started);
                if elapsed < CARD_EXIT {
                    let dim = exit_dim(elapsed);
                    let last_panel = self.panel;
                    self.render_content(
                        last_panel,
                        font_family,
                        true,
                        |surface, style| card_height(surface, style, &previous),
                        |surface, style| {
                            let mut discarded = Vec::new();
                            draw_card_dim(
                                surface,
                                style,
                                &previous,
                                Duration::ZERO,
                                review_window,
                                dim,
                                &std::collections::HashMap::new(),
                                now,
                                255,
                                &[],
                                &mut discarded,
                            );
                        },
                    );
                    return;
                }
                self.card_exit_started = None;
                self.card = None;
                self.card_pages = 1;
                self.card_page = 0;
                self.card_height = None;
                self.card_size_from = None;
                self.line_since.clear();
                self.render_content(None, font_family, true, |_, _| 0, |_, _| {});
                return;
            }
            self.card_exit_started = None;
            self.render_content(None, font_family, false, |_, _| 0, |_, _| {});
            return;
        }
        // 又有卡片了：取消退出计时，按正常路径绘制。
        self.card_exit_started = None;
        let content_changed = match (&self.card, &card) {
            (Some(previous), Some(next)) => !previous.same_facts(next),
            (None, None) => false,
            _ => true,
        };
        if content_changed {
            self.card_since = None;
        }
        let elapsed = if card.is_some() && panel.is_some() {
            let since = *self.card_since.get_or_insert(now);
            now.saturating_duration_since(since)
        } else {
            self.card_since = None;
            Duration::ZERO
        };
        // 片段级变化检测：先按指纹登记首次出现时刻，再算每个片段的年龄。
        // 只保留当前卡面还存在的指纹，避免长期运行时表无限增长。
        let mut motion = std::collections::HashMap::new();
        if let Some(next) = &card {
            let live: Vec<u64> = next
                .sections()
                .iter()
                .flat_map(|section| section.lines.iter().map(CardLine::revision))
                .collect();
            self.line_since.retain(|key, _| live.contains(key));
            for key in live {
                let since = *self.line_since.entry(key).or_insert(now);
                motion.insert(key, now.saturating_duration_since(since));
            }
        } else {
            self.line_since.clear();
        }
        // 整卡淡入（需求 §8）：只在卡第一次出现时做，内容变化不重放。
        match (&self.card, &card) {
            (None, Some(_)) => {
                self.card_first_shown = Some(now);
            }
            (Some(_), None) => {
                self.card_first_shown = None;
            }
            _ => {}
        }
        let fade_in = match self.card_first_shown {
            Some(since) => {
                let elapsed = now.saturating_duration_since(since);
                let span = CARD_FADE_IN.as_millis().max(1) as u32;
                let done = elapsed.as_millis().min(span as u128) as u32;
                (255u32 * done / span) as u8
            }
            None => 255,
        };
        // 删除的事实先记成「幽灵行」，下一帧起在原位淡出 220ms。
        let mut ghosts = std::mem::take(&mut self.ghost_rows);
        ghosts.retain(|(_, _, since)| now.saturating_duration_since(*since) < CARD_EXIT_FADE);
        let mut drawn_rows: Vec<(u64, String, i32)> = Vec::new();
        let mut pages = self.card_pages;
        // 高度过渡：内容变多/变少时窗口高度在 190ms 内平滑长/缩，行不会被硬切。
        let grow = self.card_size_from;
        let mut target_height: Option<i32> = None;
        // 不再按时间自动翻页：卡片始终显示第一页，剩下的折叠成「还有 N 条」。
        let changed = card != self.card || self.card_page != 0;
        self.render_content(
            panel.filter(|_| card.is_some()),
            font_family,
            changed,
            |surface, style| {
                let target = card
                    .as_ref()
                    .map_or(0, |card| card_height(surface, style, card));
                target_height = Some(target);
                match grow {
                    Some((from, start)) if card.is_some() => {
                        let elapsed = now.saturating_duration_since(start);
                        if elapsed >= CARD_GROW {
                            target
                        } else {
                            let t = elapsed.as_secs_f32() / CARD_GROW.as_secs_f32();
                            let eased = t * t * (3.0 - 2.0 * t);
                            (f32::from(from as i16) + (target - from) as f32 * eased).round() as i32
                        }
                    }
                    _ => target,
                }
            },
            |surface, style| {
                if let Some(card) = &card {
                    pages = draw_card(
                        surface,
                        style,
                        card,
                        elapsed,
                        review_window,
                        &motion,
                        now,
                        fade_in,
                        &ghosts,
                        &mut drawn_rows,
                    );
                }
            },
        );
        // 被删掉的事实在原位淡出（需求 §7.7）：上一帧有、这一帧没有的行，
        // 保留文字和纵坐标，交给下一帧按 220ms 淡出。
        let live_rows: Vec<u64> = drawn_rows
            .iter()
            .map(|(revision, _, _)| *revision)
            .collect();
        for (revision, text, y) in self.last_rows.drain(..) {
            if !live_rows.contains(&revision) {
                ghosts.push((text, y, now));
            }
        }
        self.last_rows = drawn_rows;
        self.ghost_rows = ghosts;
        if let Some(target) = target_height {
            if self.card_height != Some(target) {
                self.card_size_from = self.card_height.map(|height| (height, now));
                self.card_height = Some(target);
            }
        }
        self.card = card;
        self.card_pages = pages;
        // 纯文字卡不分页：页号恒为第一页。
        self.card_page = 0;
    }
}

impl Drop for CaptionWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

pub struct Window {
    windows: Vec<CaptionWindow>,
    police_card: CaptionWindow,
    police_alert: CaptionWindow,
    lyrics_window: CaptionWindow,
    lyrics: lyrics_view::View,
}

impl Window {
    pub fn create(module: HMODULE) -> Result<Self> {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: CLASS,
            ..unsafe { zeroed() }
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let windows = (0..3)
            .map(|_| CaptionWindow::create(module))
            .collect::<Result<_>>()?;
        let police_card = CaptionWindow::create(module)?;
        let police_alert = CaptionWindow::create(module)?;
        let lyrics_window = CaptionWindow::create(module)?;
        Ok(Self {
            windows,
            police_card,
            police_alert,
            lyrics_window,
            lyrics: lyrics_view::View::default(),
        })
    }

    pub fn run(
        &mut self,
        pid: u32,
        shared: &Mutex<Hud>,
        controls: &LiveControls,
        mut report: Option<&mut Report>,
        settings: &Settings,
        directory: &Path,
        log: &Path,
    ) {
        let mut enabled = settings.show_subtitles;
        let mut visible_channels = settings.channels;
        let mut channel_hotkeys = settings.channel_hotkeys();
        let mut settings = settings.clone();
        let settings_file = directory.join("hearclear.json");
        let mut settings_stamp = file_stamp(&settings_file);
        let mut layout = None;
        let mut layout_stamp = None;
        let mut last_layout_error = None;
        let mut last_displays = Channel::ALL.map(|channel| settings.channel_display(channel));
        let mut last_lyrics_mode = None;
        let mut last_lyric_animation = false;
        let mut last_layout: Option<(LayoutInputs, PanelLayout)> = None;
        let mut next_refresh = Instant::now();
        let mut allow_motion = true;
        let mut toggle_key = KeyPress::default();
        let mut setup_key = KeyPress::default();
        let mut channel_keys = Channel::ALL.map(|_| KeyPress::default());
        loop {
            let mut message: MSG = unsafe { zeroed() };
            while unsafe { PeekMessageW(&mut message, 0, 0, 0, PM_REMOVE) } != 0 {
                if message.message == WM_QUIT {
                    return;
                }
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let now = Instant::now();
            let refresh = now >= next_refresh;
            if refresh {
                next_refresh = now + Duration::from_millis(500);
                last_layout = None;
                allow_motion = motion_enabled();
                let stamp = file_stamp(&settings_file);
                if stamp != settings_stamp {
                    settings_stamp = stamp;
                    match Settings::read(&settings_file) {
                        Ok(next) => {
                            if next.show_subtitles != settings.show_subtitles {
                                enabled = next.show_subtitles;
                            }
                            visible_channels = next.channels;
                            channel_hotkeys = next.channel_hotkeys();
                            controls.apply(&next);
                            settings = next;
                        }
                        Err(error) => {
                            record(log, &format!("HearClear settings update rejected: {error}"))
                        }
                    }
                }

                let target = if settings.use_custom_layout {
                    settings.layout_path(directory)
                } else {
                    Ok(None)
                };
                match target {
                    Ok(path) => {
                        let stamp = path.map(|p| {
                            let stamp = file_stamp(&p);
                            (p, stamp)
                        });
                        if stamp != layout_stamp {
                            layout = reload_layout(stamp.as_ref().map(|(p, _)| p.as_path()), log);
                            layout_stamp = stamp;
                        }
                        last_layout_error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if last_layout_error.as_ref() != Some(&message) {
                            record(log, &format!("HUD layout unavailable: {message}"));
                            last_layout_error = Some(message);
                        }
                        layout_stamp = None;
                        layout = None;
                    }
                }
            }
            let foreground = foreground_bounds(pid);
            let key = |vk| unsafe { GetAsyncKeyState(i32::from(vk)) < 0 };
            let modifiers = Modifiers {
                ctrl: key(VK_CONTROL),
                shift: key(VK_SHIFT),
                alt: key(VK_MENU),
            };
            let active = foreground.is_some() && !key(VK_LWIN) && !key(VK_RWIN);
            if toggle_key.pressed(settings.toggle_hotkey, key, modifiers, active) {
                enabled = !enabled;
                record(
                    log,
                    &format!(
                        "HearClear subtitle display {}",
                        if enabled { "on" } else { "off" }
                    ),
                );
            }
            if setup_key.pressed(settings.settings_hotkey, key, modifiers, active) {
                let setup = directory.join("HearClear-Setup.exe");
                if let Err(error) = Command::new(setup).spawn() {
                    record(log, &format!("Could not open HearClear setup: {error}"));
                }
            }
            for (index, channel) in Channel::ALL.into_iter().enumerate() {
                if channel_keys[index].pressed(channel_hotkeys[index], key, modifiers, active) {
                    if !enabled {
                        visible_channels = Channels::HIDDEN;
                        enabled = true;
                    }
                    if visible_channels.toggle(channel) {
                        // A channel disabled by default may still be opened for this session.
                        controls.enable_channel(channel);
                    }
                }
            }

            let mut hud = shared.lock().map(|value| value.clone()).unwrap_or_default();
            let active_bounds = foreground.filter(|_| enabled);
            if let Some(lyrics) = hud.lyrics.as_ref().filter(|_| visible_channels.music) {
                for channel in [Channel::Radio, Channel::Npc] {
                    let index = channel as usize;
                    for line in [&mut hud.captions[index], &mut hud.companions[index]] {
                        if line
                            .as_ref()
                            .is_some_and(|caption| lyric_duplicate(lyrics, caption))
                        {
                            *line = None;
                        }
                    }
                }
            }
            let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout.as_ref());
            let animate =
                lyrics_mode == LyricsMode::Scroll && allow_motion && !settings.steady_lyrics;
            let tick = self.lyrics.update(now, hud.lyrics, lyrics_mode, animate);
            if hud.captions[Channel::Radio as usize].is_some()
                || hud.companions[Channel::Radio as usize].is_some()
                || self.lyrics.visible(lyrics_mode)
            {
                hud.captions[Channel::Npc as usize] = None;
                hud.companions[Channel::Npc as usize] = None;
            }
            let police_mode = settings.subtitle_styles.police_display;
            let recent = settings.subtitle_styles.police_feed == PoliceFeedMode::Recent;
            let has_caption = |channel: Channel| {
                hud.captions[channel as usize].is_some()
                    || hud.companions[channel as usize].is_some()
            };
            let active = [
                visible_channels.radio && has_caption(Channel::Radio),
                visible_channels.music && self.lyrics.visible(lyrics_mode),
                visible_channels.npc && has_caption(Channel::Npc),
                visible_channels.police
                    && police_mode.shows_radio()
                    && if recent {
                        hud.police_broadcasts
                            .iter()
                            .any(|entry| now < entry.show_until)
                    } else {
                        has_caption(Channel::Police)
                    },
                visible_channels.police && police_mode.shows_card() && hud.police.is_some(),
            ];
            let alert_field = hud
                .police
                .as_ref()
                .and_then(|card| {
                    card.fields.iter().find(|field| {
                        // 重大事件提醒只在事发后 6 秒内单独弹出（需求 §9：3～6 秒）；
                        // 同一句重复播报文字不变，窗口内容不变，不会再弹一次。
                        field.kind == CardFieldKind::Event && field.age.is_some_and(|age| age < 6)
                    })
                })
                .cloned();
            let notice_panel = active_bounds
                .filter(|_| active[4] && alert_field.is_some())
                .map(|bounds| alert_panel(bounds, &settings));
            let [radio_panel, lyrics_panel, npc_panel, broadcast_panel, card_panel] = active_bounds
                .map(|viewport| {
                    let inputs = LayoutInputs {
                        viewport,
                        visible: active,
                        alert: notice_panel,
                    };
                    if last_layout
                        .as_ref()
                        .is_none_or(|(previous, _)| *previous != inputs)
                    {
                        let panels = compose_panels(
                            viewport,
                            &settings,
                            layout.as_ref(),
                            active,
                            notice_panel,
                        );
                        last_layout = Some((inputs, panels));
                    }
                    last_layout
                        .as_ref()
                        .map_or_else(PanelLayout::default, |(_, panels)| *panels)
                })
                .unwrap_or_default();
            let displays = Channel::ALL.map(|channel| settings.channel_display(channel));
            for ((channel, module, panel), window) in [
                (Channel::Radio, Module::Dialogue, radio_panel),
                (Channel::Npc, Module::Npc, npc_panel),
                (Channel::Police, Module::PoliceRadio, broadcast_panel),
            ]
            .into_iter()
            .zip(&mut self.windows)
            {
                let index = channel as usize;
                let family = settings.subtitle_styles.blocks.get(module).font_family();
                let modified = last_displays[index] != displays[index];
                if channel == Channel::Police && recent {
                    let broadcasts = hud
                        .police_broadcasts
                        .iter()
                        .filter(|entry| panel.is_some() && now < entry.show_until)
                        .take(usize::from(settings.subtitle_styles.recent_police_lines()))
                        .cloned()
                        .collect();
                    window.broadcasts(
                        broadcasts,
                        panel,
                        family,
                        displays[index],
                        modified,
                        allow_motion,
                        now,
                    );
                } else {
                    window.caption(
                        hud.captions[index].take(),
                        hud.companions[index].take(),
                        panel,
                        family,
                        displays[index],
                        modified,
                        module,
                    );
                }
            }
            let police_font = settings.subtitle_styles.blocks.police_status.font_family();
            let review_window = card_review_window(settings.subtitle_styles.police_idle_seconds());
            self.police_alert.card(
                alert_field.as_ref().map(|field| PoliceCard {
                    heading: field.value.clone(),
                    heading_age: None,
                    fields: Vec::new(),
                    stars: None,
                    lost: false,
                    reported: false,
                }),
                notice_panel,
                police_font,
                now,
                review_window,
            );
            // 上面的弹窗是**同一份事实的第二个视图**，不是把事实搬走。
            // 以前这里会把那行 `Event` 从卡片里 `retain` 掉，卡片于是只剩年龄和
            // 种族两行（现场日志：`card 0s | 警情动态 | 30多岁 | 白人男性`）；
            // 弹窗把那行摘走之后卡片若变空还会被置 `None`，于是「卡片没常驻」。
            // 现在两边都显示同一行，卡片只由 `Stream::reset`（换频道、断流）清掉。
            self.police_card
                .card(hud.police, card_panel, police_font, now, review_window);
            let view = &mut self.lyrics;
            let index = Channel::Music as usize;
            self.lyrics_window.render(
                lyrics_panel.filter(|_| view.visible(lyrics_mode)),
                settings.subtitle_styles.blocks.lyrics.font_family(),
                tick || last_displays[index] != displays[index]
                    || last_lyrics_mode != Some(lyrics_mode)
                    || last_lyric_animation != animate,
                |surface, style| {
                    view.draw(surface, style, displays[index], lyrics_mode, now, animate)
                },
            );
            if refresh {
                if let Some(report) = &mut report {
                    let display = HudStatus {
                        master_on: enabled,
                        switches: visible_channels,
                        foreground: foreground.is_some(),
                        visible: Channels {
                            radio: self.windows[0].visible,
                            music: self.lyrics_window.visible,
                            npc: self.windows[1].visible,
                            police: self.windows[2].visible
                                || self.police_card.visible
                                || self.police_alert.visible,
                        },
                    };
                    let viewport = foreground.map(|[_, _, w, h]| [w, h]).or(report.viewport);
                    let previous = (
                        report.channels,
                        report.details.clone(),
                        report.loaded.clone(),
                        report.hud,
                        report.viewport,
                    );
                    let updated = (
                        hud.status,
                        hud.detail.clone(),
                        hud.loaded.clone(),
                        Some(display),
                        viewport,
                    );
                    if previous != updated {
                        report.channels = updated.0;
                        report.details = updated.1;
                        report.loaded = updated.2;
                        report.hud = updated.3;
                        report.viewport = updated.4;
                        if let Err(error) = report.write(directory) {
                            report.channels = previous.0;
                            report.details = previous.1;
                            report.loaded = previous.2;
                            report.hud = previous.3;
                            report.viewport = previous.4;
                            record(
                                log,
                                &format!("HearClear status could not be saved: {error}"),
                            );
                        }
                    }
                }
            }
            last_displays = displays;
            last_lyrics_mode = Some(lyrics_mode);
            last_lyric_animation = animate;
            thread::sleep(Duration::from_millis(16));
        }
    }
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn reload_layout(path: Option<&Path>, log: &Path) -> Option<HudLayout> {
    let path = path?;
    match HudLayout::read(path) {
        Ok(Some(layout)) => {
            record(log, &format!("HUD layout loaded from {}", path.display()));
            Some(layout)
        }
        Ok(None) => {
            record(
                log,
                &format!("HUD layout file unavailable: {}", path.display()),
            );
            None
        }
        Err(error) => {
            record(
                log,
                &format!("HUD layout {} rejected: {error}", path.display()),
            );
            None
        }
    }
}

fn foreground_bounds(pid: u32) -> Option<[i32; 4]> {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    if owner != pid || unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let mut rect: RECT = unsafe { zeroed() };
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0
        || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
    {
        return None;
    }
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    (width >= 320 && height >= 200).then_some([origin.x, origin.y, width, height])
}

fn motion_enabled() -> bool {
    let mut enabled = 1i32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || enabled != 0
}

fn lyric_duplicate(lyrics: &crate::radio::Lyrics, caption: &Caption) -> bool {
    fn key(value: &str) -> String {
        value
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .take(250)
            .collect()
    }
    if !lyrics.show_neighbors {
        return false;
    }
    let start = lyrics.index.saturating_sub(1);
    let variants = lyrics
        .song
        .cues
        .iter()
        .skip(start)
        .take(3)
        .flat_map(|cue| [&cue.source, &cue.translation]);
    let caption = [key(&caption.cue.source), key(&caption.cue.translation)];
    variants
        .map(|lyric| key(lyric))
        .any(|lyric| lyric.chars().count() >= 6 && caption.contains(&lyric))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCHITTEST {
        return HTTRANSPARENT as isize;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn encode(text: &str) -> Vec<u16> {
    text.trim().encode_utf16().collect()
}

fn caption_edge(font: i32) -> i32 {
    (font / 3).max(4)
}

fn caption_text(caption: &Caption, display: Display) -> (Vec<u16>, Vec<u16>) {
    let source = caption.cue.source.trim();
    let translation = caption.cue.translation.trim();
    let primary = if display == Display::Source && !source.is_empty() || translation.is_empty() {
        source
    } else {
        translation
    };
    let original = if display == Display::Bilingual && source != primary {
        encode(source)
    } else {
        Vec::new()
    };
    (encode(primary), original)
}

fn draw_caption(
    surface: &mut Surface,
    style: HudPanel,
    caption: &Caption,
    display: Display,
    kind: Module,
) {
    let height = surface.size()[1];
    let edge = caption_edge(style.font_size);
    let position = |content_height: i32| {
        let top = style
            .top_inset
            .unwrap_or_else(|| (height - content_height - edge).max(edge))
            .max(3);
        (top, (top + content_height).min(height))
    };
    if kind == Module::PoliceRadio {
        let row = BroadcastRow::measure(surface, caption, display, style);
        let (top, bottom) = position(row.height());
        row.draw(surface, top, bottom, style, true);
    } else {
        let rows = DialogueRows::measure(surface, caption, display, kind, style);
        let (top, bottom) = position(rows.height());
        rows.draw(surface, top, bottom, style);
    }
}

fn draw_dialogue_pair(
    surface: &mut Surface,
    style: HudPanel,
    primary: &Caption,
    companion: &Caption,
    display: Display,
    kind: Module,
) {
    let primary = DialogueRows::measure(surface, primary, display, kind, style);
    let companion = DialogueRows::measure(surface, companion, display, kind, style);
    let edge = caption_edge(style.font_size);
    let height = surface.size()[1];
    let available_top = style.top_inset.unwrap_or(0).max(3);
    let top = style
        .top_inset
        .unwrap_or((height - primary.height() - companion.height() - 2 * edge).max(edge))
        .max(3);
    if top + companion.height() + edge + primary.height() <= height {
        companion.draw(surface, top, top + companion.height(), style);
        let top = top + companion.height() + edge;
        primary.draw(surface, top, top + primary.height(), style);
    } else {
        let top = style
            .top_inset
            .unwrap_or((height - primary.height() - edge).max(available_top))
            .max(3);
        primary.draw(surface, top, (top + primary.height()).min(height), style);
    }
}

struct DialogueRows {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    accent: [u8; 3],
    prefix_size: i32,
    font_size: i32,
    original_size: i32,
    first: Option<InlineLine>,
    body_height: i32,
    original_height: i32,
}

impl DialogueRows {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        kind: Module,
        style: HudPanel,
    ) -> Self {
        let (primary, original) = caption_text(caption, display);
        let label = if kind == Module::Npc {
            "路人："
        } else if caption.podcast {
            "播客："
        } else {
            "电台："
        };
        let accent = kind.default_inks()[0];
        let label = encode(label);
        let preferred = style.font_size;
        let edge = caption_edge(preferred);
        let width = (surface.size()[0] - 2 * edge).max(1);
        let available =
            (style.content_height_limit() - edge - style.top_inset.unwrap_or(edge).max(3)).max(1);
        let measure_primary = |surface: &mut Surface, size: i32| {
            let prefix_size = (style.prefix_size * size / preferred).clamp(1, (width / 5).max(1));
            let first = (style.paint.prefix.opacity != 0 && !primary.is_empty()).then(|| {
                let prefix_width = surface.text_width(&label, prefix_size, false);
                let prefix_height = surface.measure(&label, width, prefix_size, false, SINGLE);
                InlineLine::measure(
                    surface,
                    &primary,
                    width,
                    size,
                    false,
                    [prefix_width, prefix_height],
                    0,
                )
            });
            let height = first.as_ref().map_or_else(
                || surface.measure(&primary, width, size, false, LEFT | WRAP),
                InlineLine::height,
            );
            (first, height, prefix_size)
        };
        let min = (preferred * 2 / 3).max(12).min(preferred);
        let mut font_size = preferred;
        let (mut first, mut body_height, mut prefix_size) = measure_primary(surface, font_size);
        // 缩字只算「允许」时的兜底：默认关，字号就是设定值，多了换行。
        if style.fit_text {
            for smaller in [(preferred * 5 / 6).max(min), min] {
                if body_height <= available || smaller >= font_size {
                    break;
                }
                font_size = smaller;
                (first, body_height, prefix_size) = measure_primary(surface, font_size);
            }
        }
        let original_size = (font_size * 4 / 5).max(9).min(font_size);
        let original_height = if !original.is_empty() {
            surface.with_original(|surface| {
                let remaining = (available - body_height).max(0);
                let line = surface.measure(&original, width, original_size, false, SINGLE);
                if remaining >= line {
                    surface
                        .measure(&original, width, original_size, false, LEFT | WRAP)
                        .min(remaining)
                } else {
                    0
                }
            })
        } else {
            0
        };
        Self {
            primary,
            original,
            label,
            accent,
            prefix_size,
            font_size,
            original_size,
            first,
            body_height,
            original_height,
        }
    }

    fn height(&self) -> i32 {
        self.body_height + self.original_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel) {
        let font = self.font_size;
        let edge = caption_edge(style.font_size);
        let right = surface.size()[0] - edge;
        let body_end = (top + self.body_height).min(bottom);
        let body = style.paint.body;
        if let Some(first) = &self.first {
            let [prefix, line, rest] = first.left_bounds([edge, top, right, body_end]);
            surface.text(
                &self.label,
                prefix,
                self.prefix_size,
                false,
                LEFT | SINGLE | MIDDLE,
                style.paint.prefix.bgra(self.accent, 255),
            );
            surface.text(
                &self.primary[..first.first_end],
                line,
                font,
                false,
                LEFT | SINGLE | MIDDLE,
                body.bgra(WHITE, 255),
            );
            surface.text(
                &self.primary[first.rest_start..],
                rest,
                font,
                false,
                LEFT | WRAP,
                body.bgra(WHITE, 255),
            );
        } else {
            surface.text(
                &self.primary,
                [edge, top, right, body_end],
                font,
                false,
                LEFT | WRAP,
                body.bgra(WHITE, 255),
            );
        }
        if self.original_height > 0 {
            surface.with_original(|surface| {
                surface.text(
                    &self.original,
                    [
                        edge,
                        body_end,
                        right,
                        bottom.min(body_end + self.original_height),
                    ],
                    self.original_size,
                    false,
                    LEFT | WRAP,
                    body.bgra(ORIGINAL, 220),
                );
            });
        }
    }
}

fn removed_broadcast(previous: &[FeedEntry], next: &[FeedEntry]) -> Option<usize> {
    let index = previous.iter().position(|old| !next.contains(old))?;
    (index < next.len()).then_some(index)
}

/// 多条模式需要的总高度：各行量体之和加间隔与上下留白。
fn broadcast_stack_height(
    surface: &mut Surface,
    style: HudPanel,
    rows: &[&Caption],
    display: Display,
) -> i32 {
    if rows.is_empty() {
        return 0;
    }
    let gap = (style.font_size / 3).max(4);
    let top = style.top_inset.unwrap_or(gap).max(3);
    let lines: i32 = rows
        .iter()
        .map(|caption| BroadcastRow::measure(surface, caption, display, style).height())
        .sum();
    lines + gap * (rows.len() as i32 - 1).max(0) + top + gap
}

fn draw_broadcasts<'a>(
    surface: &mut Surface,
    style: HudPanel,
    broadcasts: impl IntoIterator<Item = (&'a Caption, usize, u32)>,
    display: Display,
    grow: f64,
    leave: Option<(usize, i32)>,
) -> (bool, Vec<i32>, Vec<(String, usize)>) {
    let height = surface.size()[1];
    let gap = (style.font_size / 3).max(4).min((height / 8).max(1));
    let top_edge = style.top_inset.unwrap_or(gap).max(3).min(height / 4);
    let bottom_edge = height - gap;
    let available = (bottom_edge - top_edge).max(0);
    let mut paginated = false;
    let mut part_counts = Vec::new();
    let rows: Vec<_> = broadcasts
        .into_iter()
        .filter_map(|(caption, page, age)| {
            let mut parts = BroadcastRow::fit(surface, caption, display, style, available);
            // Recorded by audio id so a later line cannot inherit the split.
            part_counts.push((caption.audio_id.clone(), parts.len().max(1)));
            if parts.is_empty() {
                return None;
            }
            paginated |= parts.len() > 1;
            let index = page % parts.len();
            // 整行按「到现在的秒数」压暗，颜色不动——和警情卡同一套曲线。
            Some((parts.swap_remove(index), row_fade(Some(age))))
        })
        .collect();
    let count = complete_rows(rows.iter().map(|(row, _)| row.height()), available, gap);
    let heights: Vec<i32> = rows.iter().map(|(row, _)| row.height()).collect();
    // A region shorter than one whole line would otherwise show nothing even
    // though a line is being spoken. Keep the newest one and clip it instead.
    let count = if count == 0 && !rows.is_empty() && available > 0 {
        1
    } else {
        count
    };
    // The newest line grows up from the bottom edge. Older lines sit on top of
    // whatever height it has reached, so they only move as it opens.
    let mut bottom = bottom_edge;
    for (index, (row, opacity)) in rows.iter().take(count).enumerate() {
        if leave.is_some_and(|(slot, _)| slot == index) {
            bottom -= leave.map(|(_, gap_left)| gap_left).unwrap_or(0);
        }
        let full = row.height();
        let visible = if index == 0 {
            (f64::from(full) * grow.clamp(0.0, 1.0)).round() as i32
        } else {
            full
        };
        if visible <= 0 {
            continue;
        }
        let top = bottom - visible;
        let clip_top = top.max(top_edge);
        let clip_bottom = bottom.min(height);
        surface.with_vertical_text_clip([clip_top, clip_bottom], |surface| {
            row.paint(surface, top, bottom, style, *opacity);
        });
        let spacing = if index == 0 {
            (f64::from(gap) * grow.clamp(0.0, 1.0)).round() as i32
        } else {
            gap
        };
        bottom = top - spacing;
    }
    (paginated, heights, part_counts)
}

struct BroadcastRow {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    accent: [u8; 3],
    sizes: [i32; 3],
    edge: i32,
    first: Option<InlineLine>,
    label_height: i32,
    main_height: i32,
    original_height: i32,
}

impl BroadcastRow {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
    ) -> Self {
        let (primary, original) = caption_text(caption, display);
        let (speaker, accent) = police_label(&caption.cue.speaker);
        let label = if style.paint.prefix.opacity == 0 {
            Vec::new()
        } else {
            encode(&format!("{speaker}："))
        };
        let sizes = [style.font_size, style.prefix_size, style.secondary_size];
        Self::parts(surface, [primary, original, label], accent, sizes, true)
    }

    fn parts(
        surface: &mut Surface,
        [primary, original, label]: [Vec<u16>; 3],
        accent: [u8; 3],
        [font, prefix, secondary]: [i32; 3],
        allow_inline: bool,
    ) -> Self {
        let edge = caption_edge(font).min((surface.size()[0] / 8).max(0));
        let width = (surface.size()[0] - 2 * edge).max(1);
        let prefix = prefix.min((width / 5).max(1));
        let label_width = surface.text_width(&label, prefix, true);
        let first =
            (allow_inline && !label.is_empty() && !primary.is_empty() && label_width <= width / 2)
                .then(|| {
                    let lead_height = surface.measure(&label, width, prefix, true, SINGLE);
                    InlineLine::measure(
                        surface,
                        &primary,
                        width,
                        font,
                        false,
                        [label_width, lead_height],
                        0,
                    )
                });
        let label_height = if first.is_none() {
            surface.measure(&label, width, prefix, true, LEFT | WRAP)
        } else {
            0
        };
        let main_height = first.as_ref().map_or_else(
            || surface.measure(&primary, width, font, false, LEFT | WRAP),
            InlineLine::height,
        );
        let original_height = surface.with_original(|surface| {
            surface.measure(&original, width, secondary, false, LEFT | WRAP)
        });
        Self {
            primary,
            original,
            label,
            accent,
            sizes: [font, prefix, secondary],
            edge,
            first,
            label_height,
            main_height,
            original_height,
        }
    }

    fn fit(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
        available: i32,
    ) -> Vec<Self> {
        let minimum = (style.font_size * 2 / 3).max(11).min(style.font_size);
        let scale = |size: i32, font: i32| (size * font / style.font_size).max(1);
        let mut current = Self::measure(surface, caption, display, style);
        if current.height() <= available {
            return vec![current];
        }
        let mut previous = style.font_size;
        let shrink = if style.fit_text {
            &[(style.font_size * 5 / 6).max(minimum), minimum][..]
        } else {
            &[][..]
        };
        for font in shrink.iter().copied() {
            if font == previous {
                continue;
            }
            previous = font;
            current = Self::parts(
                surface,
                [current.primary, current.original, current.label],
                current.accent,
                [
                    font,
                    scale(style.prefix_size, font),
                    scale(style.secondary_size, font),
                ],
                true,
            );
            if current.height() <= available {
                return vec![current];
            }
        }

        // A single message can be taller than the entire configured region.
        // Page the wrapped translation and original, keeping their order.
        let mut label = current.label;
        let sizes = current.sizes.map(|size| size.min((available / 2).max(1)));
        let heading = Self::parts(
            surface,
            [Vec::new(), Vec::new(), label.clone()],
            current.accent,
            sizes,
            false,
        );
        let label_height = if heading.label_height * 2 > available {
            label.clear();
            0
        } else {
            heading.label_height
        };
        let body_height = available - label_height;
        let width = (surface.size()[0] - 2 * heading.edge).max(1);
        let primary = String::from_utf16_lossy(&current.primary);
        let original = String::from_utf16_lossy(&current.original);
        let translate = |surface: &mut Surface, text: &str, font| {
            CardText::measure_rows(surface, text, None, width, [font, font], 0, body_height)
        };
        let mut rows = Vec::new();
        if !primary.is_empty() {
            rows.extend(
                translate(surface, &primary, sizes[0])
                    .into_iter()
                    .map(|part| {
                        Self::parts(
                            surface,
                            [part.text, Vec::new(), label.clone()],
                            current.accent,
                            sizes,
                            false,
                        )
                    }),
            );
        }
        if !original.is_empty() {
            let parts = surface.with_original(|surface| translate(surface, &original, sizes[2]));
            rows.extend(parts.into_iter().map(|part| {
                Self::parts(
                    surface,
                    [Vec::new(), part.text, label.clone()],
                    current.accent,
                    sizes,
                    false,
                )
            }));
        }
        rows
    }

    fn height(&self) -> i32 {
        self.label_height + self.main_height + self.original_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, latest: bool) {
        self.paint(surface, top, bottom, style, if latest { 255 } else { 205 });
    }

    fn paint(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, opacity: u8) {
        let [font, prefix_size, original_size] = self.sizes;
        let edge = self.edge;
        let right = surface.size()[0] - edge;
        let prefix = style.paint.prefix.bgra(self.accent, opacity);
        let body = style.paint.body;
        let ink = body.bgra(WHITE, opacity);
        let body_top = (top + self.label_height).min(bottom);
        let split = (body_top + self.main_height).min(bottom);
        if let Some(first) = &self.first {
            let [label, line, rest] = first.left_bounds([edge, top, right, split]);
            surface.text(
                &self.label,
                label,
                prefix_size,
                true,
                LEFT | SINGLE | MIDDLE,
                prefix,
            );
            surface.text(
                &self.primary[..first.first_end],
                line,
                font,
                false,
                LEFT | SINGLE | MIDDLE,
                ink,
            );
            surface.text(
                &self.primary[first.rest_start..],
                rest,
                font,
                false,
                LEFT | WRAP,
                ink,
            );
        } else {
            surface.text(
                &self.label,
                [edge, top, right, body_top],
                prefix_size,
                true,
                LEFT | WRAP,
                prefix,
            );
            surface.text(
                &self.primary,
                [edge, body_top, right, split],
                font,
                false,
                LEFT | WRAP,
                ink,
            );
        }
        surface.with_original(|surface| {
            surface.text(
                &self.original,
                [edge, split, right, bottom],
                original_size,
                false,
                LEFT | WRAP,
                body.bgra(ORIGINAL, opacity.min(215)),
            );
        });
    }
}

fn police_label(speaker: &str) -> (&str, [u8; 3]) {
    use crate::police_status::{speaker_kind, SpeakerKind};
    // 颜色沿用原来的三档。军方和空中单位是后加的两种说话人，各自用一个不和旧角色撞车的颜色。
    match speaker_kind(speaker) {
        SpeakerKind::Dispatch => ("调度中心", AMBER),
        SpeakerKind::AirSupport => ("空中支援", [222, 209, 140]),
        SpeakerKind::AirUnit => ("空中单位", [196, 206, 150]),
        SpeakerKind::Ground => ("地面警员", [241, 188, 142]),
        SpeakerKind::Military => ("军方", [155, 196, 175]),
        SpeakerKind::Channel => ("警用频道", AMBER),
        SpeakerKind::Other => (speaker.trim(), AMBER),
    }
}

/// 方案 §07.3 的时间桶（刚刚 / N 秒前 / N分M秒前 / N 分钟前 / N 小时前）。
fn age_label(seconds: u32) -> String {
    crate::police_status::lifecycle::format_age(f64::from(seconds))
}

struct CardText {
    text: Vec<u16>,
    age: Vec<u16>,
    text_height: i32,
    height: i32,
    age_column: i32,
    /// 需要多种颜色时的分段；空表示整行用 `text` 单色画。
    runs: Vec<CardRun>,
}

/// 一行里的一段文字。`alert` 为真时用强调色（`inks[1]`）画；
/// `muted` 为真时用未确认色（`inks[2]`，#BFC4CC）画（需求 §7.6）。
struct CardRun {
    text: Vec<u16>,
    alert: bool,
    muted: bool,
    width: i32,
}

impl CardText {
    fn measure(
        surface: &mut Surface,
        text: &str,
        age: Option<u32>,
        width: i32,
        sizes: [i32; 2],
        bold: bool,
        age_column: i32,
    ) -> Self {
        let [font, age_size] = sizes;
        let text = encode(text);
        let age = age.map_or_else(Vec::new, |value| encode(&age_label(value)));
        let age_column = if age.is_empty() { 0 } else { age_column };
        let text_height =
            surface.measure(&text, (width - age_column).max(1), font, bold, LEFT | WRAP);
        let age_height = surface.measure(&age, width, age_size, false, LEFT | SINGLE);
        let height = if age_column == 0 {
            text_height + age_height
        } else {
            text_height.max(age_height)
        };
        Self {
            text,
            age,
            text_height,
            height,
            age_column,
            runs: Vec::new(),
        }
    }

    /// 带颜色的行：整行放得下才算成立。
    ///
    /// 放不下就返回 `None`，让调用方退回单色分行——多色还要按段折行，而卡面
    /// 里唯一需要两种颜色的就是「位置 + 载具」那一行，长到要换行时把颜色丢给
    /// 整行反而更清楚。
    fn measure_spans(
        surface: &mut Surface,
        spans: &[crate::police_status::CardSpan],
        age: Option<u32>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
    ) -> Option<Self> {
        let [font, age_size] = sizes;
        let age = age.map_or_else(Vec::new, |value| encode(&age_label(value)));
        let age_column = if age.is_empty() { 0 } else { age_column };
        let text_width = (width - age_column).max(1);
        let mut runs = Vec::new();
        let mut joined = String::new();
        let mut total = 0;
        for span in spans {
            let text = encode(&span.text);
            let span_width = surface.text_width(&text, font, false);
            total += span_width;
            joined.push_str(&span.text);
            runs.push(CardRun {
                text,
                alert: span.alert,
                muted: span.muted,
                width: span_width,
            });
        }
        if runs.is_empty() || total > text_width {
            return None;
        }
        let text = encode(&joined);
        let text_height = surface.measure(&text, text_width, font, false, LEFT | SINGLE);
        let age_height = surface.measure(&age, width, age_size, false, LEFT | SINGLE);
        let height = if age_column == 0 {
            text_height + age_height
        } else {
            text_height.max(age_height)
        };
        Some(Self {
            text,
            age,
            text_height,
            height,
            age_column,
            runs,
        })
    }

    fn measure_rows(
        surface: &mut Surface,
        text: &str,
        mut age: Option<u32>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
        page_height: i32,
    ) -> Vec<Self> {
        let mut remaining = text;
        let mut rows = Vec::new();
        loop {
            let value = Self::measure(surface, remaining, age, width, sizes, false, age_column);
            if value.height <= page_height || remaining.is_empty() {
                rows.push(value);
                break;
            }
            let ends: Vec<_> = remaining
                .char_indices()
                .skip(1)
                .map(|(index, _)| index)
                .chain(std::iter::once(remaining.len()))
                .collect();
            let count = ends.partition_point(|&end| {
                Self::measure(
                    surface,
                    &remaining[..end],
                    age,
                    width,
                    sizes,
                    false,
                    age_column,
                )
                .height
                    <= page_height
            });
            if count == 0 {
                // Keep the timestamp on a separate row when the page only fits one line.
                if age.is_some() {
                    let time = Self::measure(surface, "", age, width, sizes, false, 0);
                    if time.height <= page_height {
                        rows.push(time);
                        age = None;
                        continue;
                    }
                }
                rows.push(value);
                break;
            }
            let end = ends[count - 1];
            let end = if remaining[..end].ends_with(|ch: char| ch.is_ascii_alphanumeric())
                && remaining[end..].starts_with(|ch: char| ch.is_ascii_alphanumeric())
            {
                remaining[..end]
                    .rfind(char::is_whitespace)
                    .filter(|split| *split >= end / 2)
                    .unwrap_or(end)
            } else {
                end
            };
            rows.push(Self::measure(
                surface,
                &remaining[..end],
                age,
                width,
                sizes,
                false,
                age_column,
            ));
            remaining = remaining[end..].trim_start();
            if remaining.is_empty() {
                break;
            }
            age = None;
        }
        rows
    }

    fn draw(
        &self,
        surface: &mut Surface,
        [left, top, right, bottom]: [i32; 4],
        [font, age_size]: [i32; 2],
        bold: bool,
        [text_ink, age_ink, muted_ink]: [[u8; 4]; 3],
        gap: i32,
    ) {
        let text_right = right - self.age_column;
        let text_bottom = bottom.min(top + self.text_height);
        if self.runs.is_empty() {
            surface.text(
                &self.text,
                [left, top, text_right, text_bottom],
                font,
                bold,
                LEFT | WRAP,
                text_ink,
            );
        } else {
            // 分段逐段画：每段的宽度在度量时已经算好，这里只累加横坐标。
            let mut x = left;
            for run in &self.runs {
                surface.text(
                    &run.text,
                    [x, top, (x + run.width + 2).min(text_right), text_bottom],
                    font,
                    bold,
                    LEFT | SINGLE,
                    if run.alert {
                        age_ink
                    } else if run.muted {
                        muted_ink
                    } else {
                        text_ink
                    },
                );
                x += run.width;
            }
        }
        let age_bounds = if self.age_column == 0 {
            [left, text_bottom, right, bottom]
        } else {
            [text_right + gap, top, right, bottom]
        };
        // 方案 V2 §7.1 / D13：时间列右对齐，多行时只第一行带时间。
        surface.text(
            &self.age,
            age_bounds,
            age_size,
            false,
            RIGHT | SINGLE,
            age_ink,
        );
    }
}

#[cfg(test)]
mod police_card_text_tests {
    use super::*;

    #[test]
    fn an_older_broadcast_row_is_dimmed_but_keeps_its_colours() {
        assert_eq!(row_fade(Some(0)), 255);
        assert_eq!(row_fade(Some(3)), 255);
        assert!(row_fade(Some(20)) < 255);
        assert!(row_fade(Some(20)) > 200);
        assert_eq!(row_fade(Some(120)), 200);
        assert_eq!(row_fade(Some(900)), 200);
        // 压暗只动 alpha，三个颜色通道保持原样。
        assert_eq!(scale_alpha([10, 200, 30, 255], 70), [10, 200, 30, 70]);
        assert_eq!(scale_alpha([10, 200, 30, 128], 0), [10, 200, 30, 0]);
    }

    #[test]
    fn an_oversized_report_carries_its_full_text_to_additional_rows() -> Result<()> {
        let mut surface = Surface::new(120, 160)?;
        let text = "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下";
        let width = 120;
        let font = 20;
        let page_height = surface.measure(&encode("警情"), width, font, false, LEFT | WRAP);
        let rows =
            CardText::measure_rows(&mut surface, text, None, width, [font, 12], 0, page_height);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.height <= page_height));
        let text_from_rows: Vec<_> = rows.into_iter().flat_map(|row| row.text).collect();
        assert_eq!(text_from_rows, encode(text));
        Ok(())
    }

    #[test]
    fn long_bilingual_broadcast_keeps_both_languages_in_complete_pages() -> Result<()> {
        let mut surface = Surface::new(150, 108)?;
        let panel = HudPanel::place(
            Module::PoliceRadio,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let caption = sample_caption(
            "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下",
            "Last seen at the north side of the docks continuing east across the parking lot under the bridge",
            "dispatch",
        );
        let rows = BroadcastRow::fit(&mut surface, &caption, Display::Bilingual, panel, 58);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.height() <= 58));
        let normalized = |text: &str| {
            text.chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
        };
        let primary: Vec<_> = rows
            .iter()
            .flat_map(|row| row.primary.iter().copied())
            .collect();
        let original: Vec<_> = rows
            .iter()
            .flat_map(|row| row.original.iter().copied())
            .collect();
        assert_eq!(
            normalized(&String::from_utf16_lossy(&primary)),
            normalized(&caption.cue.translation)
        );
        assert_eq!(
            normalized(&String::from_utf16_lossy(&original)),
            normalized(&caption.cue.source)
        );
        Ok(())
    }
}

struct CardRow {
    section: usize,
    /// 这一行可见文字的稳定指纹（`CardLine::revision`）。用于「只有真正变化的
    /// 文字才淡入/高亮」，年龄增长与重复播报都不算变化。
    revision: u64,
    /// 该行的年龄（秒）。用于按新旧做亮度渐隐，与上游 `factExpireSec` 的新旧强调一致。
    age: Option<u32>,
    /// 这一段的名字画在这一行左边的缩进列里（每段只有第一行带）。
    label: bool,
    body: CardBody,
}

/// 一行正文。纯文字卡：只有文字行，不再画 chip 小方块。
enum CardBody {
    Line(CardText),
}

/// 取一行的纯文字（渲染端存的是 UTF-16）。
fn row_text(row: &CardRow) -> String {
    match &row.body {
        CardBody::Line(value) => String::from_utf16_lossy(&value.text),
    }
}

impl CardBody {
    fn height(&self) -> i32 {
        match self {
            Self::Line(value) => value.height,
        }
    }
}

struct CardLayout {
    heading: CardText,
    /// 每一段的段名（已编码），画在正文左侧的缩进列里。
    labels: Vec<Vec<u16>>,
    rows: Vec<CardRow>,
    padding: i32,
    gap: i32,
    line_gap: i32,
    title_size: i32,
    label_size: i32,
    /// 段名那一列的宽度；没有任何段名时为 0。
    label_column: i32,
    footer_height: i32,
}

impl CardLayout {
    fn measure(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> Self {
        let width = surface.size()[0];
        let font = style.font_size;
        // 需求 §7.6：1080p 下内边距 12、区域间距 8、行间距 4，随正文字号等比缩放。
        let padding = (font * 4 / 5).max(6).min((width / 6).max(1));
        let gap = (font * 8 / 15).max(4);
        let line_gap = (font * 4 / 15).max(2);
        let content_width = (width - 2 * padding).max(1);
        // 段名字号用「前缀字号」，只按卡片宽度收一收，免得撑破缩进列。
        let label_size = style.prefix_size.min((content_width / 2).max(1));
        let age_size = style.secondary_size;
        // 方案 §07.2：只有「位置 / 支援 / 追踪」这类有独立时效意义的行显示时间，
        // 静态人物、衣着、载具颜色与型号不逐行显示。列宽按最长标签预留，大小
        // 变化不会让正文重排（§07.3）。
        let sections = card.sections();
        let timed = card.heading_age.is_some()
            || sections.iter().any(|section| {
                section.shows_time && section.lines.iter().any(|line| line.age.is_some())
            });
        let age_column = move |minimum: i32| {
            if timed {
                minimum.max(age_size * 5).min((content_width / 3).max(1))
            } else {
                0
            }
        };
        // 标题跟着 `heading_size` 走（没填时由正文字号推出），不再自己封顶：
        // 放不下就折行，字号是用户说了算。
        let title_size = style.heading_size.min(content_width.max(font)).max(1);
        let title = if style.paint.body.opacity == 0 {
            ""
        } else {
            &card.heading
        };
        let heading = CardText::measure(
            surface,
            title,
            card.heading_age,
            content_width,
            [title_size, age_size],
            true,
            age_column(title_size * 6),
        );
        let footer_height = surface.measure(
            &encode("1/1"),
            content_width,
            age_size,
            false,
            LEFT | SINGLE,
        );
        let header_gap = if heading.height == 0 { 0 } else { 2 * gap };
        let page_body = style.content_height_limit()
            - (2 * padding + heading.height + header_gap + footer_height + gap);
        // 段名不再单占一行：先量出最宽的段名，留一条缩进列，段名画在每段
        // 第一行的左侧，正文从列后开始折行。这样每段省下一整行，页面上能多
        // 放一条事实，而「哪个字段属于哪一段」仍然一眼可读。
        let mut labels = Vec::new();
        let mut widest = 0;
        for section in &sections {
            let text = if style.paint.prefix.opacity == 0 || section.label.is_empty() {
                Vec::new()
            } else {
                encode(section.label)
            };
            if !text.is_empty() {
                widest = widest.max(surface.text_width(&text, label_size, true));
            }
            labels.push(text);
        }
        let label_column = if widest == 0 {
            0
        } else {
            (widest + line_gap).min((content_width / 3).max(1))
        };
        let page_height = page_body;
        let mut rows = Vec::new();
        for (index, section) in sections.iter().enumerate() {
            let narrow = !labels[index].is_empty();
            let first_width = if narrow {
                (content_width - label_column).max(1)
            } else {
                content_width
            };
            let mut first = true;
            for line in &section.lines {
                let width = if first && narrow {
                    first_width
                } else {
                    content_width
                };
                let mark = first && narrow;
                let time = if section.shows_time { line.age } else { None };
                if !line.spans.is_empty() {
                    if let Some(value) = CardText::measure_spans(
                        surface,
                        &line.spans,
                        time,
                        width,
                        [font, age_size],
                        age_column(font * 6),
                    ) {
                        rows.push(CardRow {
                            section: index,
                            revision: line.revision(),
                            age: line.age,
                            label: mark,
                            body: CardBody::Line(value),
                        });
                        first = false;
                        continue;
                    }
                }
                let fragments = CardText::measure_rows(
                    surface,
                    &line.text,
                    time,
                    width,
                    [font, age_size],
                    age_column(font * 6),
                    page_height,
                );
                for (part, value) in fragments.into_iter().enumerate() {
                    rows.push(CardRow {
                        section: index,
                        revision: line.revision(),
                        age: line.age,
                        label: mark && part == 0,
                        body: CardBody::Line(value),
                    });
                }
                first = false;
            }
        }
        Self {
            heading,
            labels,
            rows,
            padding,
            gap,
            line_gap,
            title_size,
            label_size,
            label_column,
            footer_height,
        }
    }

    fn rows_top(&self) -> i32 {
        let separation = if self.heading.height > 0 && !self.rows.is_empty() {
            2 * self.gap
        } else {
            0
        };
        self.padding + self.heading.height + separation
    }

    fn before_row(&self, section: usize, previous: Option<usize>) -> i32 {
        if previous == Some(section) {
            return self.line_gap;
        }
        if previous.is_some() {
            2 * self.gap
        } else {
            0
        }
    }

    fn height(&self) -> i32 {
        let mut previous = None;
        let rows = self
            .rows
            .iter()
            .map(|row| {
                let height = self.before_row(row.section, previous) + row.body.height();
                previous = Some(row.section);
                height
            })
            .sum::<i32>();
        self.rows_top() + rows + self.padding
    }

    fn pages(&self, height: i32) -> Vec<std::ops::Range<usize>> {
        if self.height() <= height || self.rows.is_empty() {
            return vec![0..self.rows.len()];
        }
        let capacity =
            (height - self.rows_top() - self.footer_height - self.padding - self.gap).max(1);
        let mut pages = Vec::new();
        let (mut start, mut used, mut previous) = (0, 0, None);
        for (index, row) in self.rows.iter().enumerate() {
            let before = self.before_row(row.section, previous);
            let current = before + row.body.height();
            let keep_section_together = if previous.is_some_and(|previous| previous != row.section)
            {
                let body_height = self.rows[index..]
                    .iter()
                    .take_while(|next| next.section == row.section)
                    .map(|next| next.body.height() + self.line_gap)
                    .sum::<i32>()
                    - self.line_gap;
                body_height + self.before_row(row.section, None) <= capacity
                    && used + before + body_height > capacity
            } else {
                false
            };
            if index != start && (used + current > capacity || keep_section_together) {
                pages.push(start..index);
                start = index;
                used = self.before_row(row.section, None) + row.body.height();
            } else {
                used += current;
            }
            previous = Some(row.section);
        }
        pages.push(start..self.rows.len());
        pages
    }
}

fn card_height(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> i32 {
    CardLayout::measure(surface, style, card).height()
}

/// 行亮度系数：3 秒内满亮，3→120 秒线性压到下限 200（约 78%）。
///
/// 纯文字卡不再靠「越旧越淡」暗示紧急度：历史情报只轻微变淡，仍保证可读
/// （需求要求历史情报保持 75%~85% 亮度），避免旧线索在余光里彻底消失。
fn row_fade(age: Option<u32>) -> u8 {
    const FADE_START: u32 = 3;
    const FADE_END: u32 = 120;
    const FLOOR: u32 = 200;
    match age {
        Some(age) if age > FADE_START => {
            let span = FADE_END - FADE_START;
            let t = (age - FADE_START).min(span);
            let value = 255 - (255 - FLOOR) * t / span;
            value as u8
        }
        _ => 255,
    }
}

/// 按亮度系数缩放 BGRA 的 alpha 通道，颜色保持不变。
fn scale_alpha(ink: [u8; 4], factor: u8) -> [u8; 4] {
    let alpha = (u16::from(ink[3]) * u16::from(factor) / 255) as u8;
    [ink[0], ink[1], ink[2], alpha]
}

/// 卡片退出动画时长：卡片内容消失后，保留最后一帧并整体淡出这么久。
const CARD_EXIT: Duration = Duration::from_millis(180);
/// 一条新出现/被改写的文字片段高亮多久（需求 §8.1：600～800ms）。
const CARD_HIGHLIGHT: Duration = Duration::from_millis(700);
/// 卡片内容高度变化时的过渡时长（需求 §8.3：150～220ms）。
const CARD_GROW: Duration = Duration::from_millis(190);
/// 事实被删除后，在原位淡出的时长（需求 §8 表：删除事实 → 对应文字淡出）。
const CARD_EXIT_FADE: Duration = Duration::from_millis(220);
/// 整卡首次出现时的淡入时长（需求 §8 表：首次出现 → 整卡淡入）。
const CARD_FADE_IN: Duration = Duration::from_millis(150);
/// 新增事实的文字淡入时长（需求 §8 表：新增事实 → 对应文字淡入）。
const CARD_APPEAR: Duration = Duration::from_millis(150);

/// 退出动画的亮度系数：180ms 内从满亮线性降到 0。
fn exit_dim(elapsed: Duration) -> u8 {
    let span = CARD_EXIT.as_millis();
    let left = span.saturating_sub(elapsed.as_millis());
    (255 * left / span.max(1)) as u8
}

fn draw_card(
    surface: &mut Surface,
    style: HudPanel,
    card: &PoliceCard,
    elapsed: Duration,
    review_window: Duration,
    motion: &std::collections::HashMap<u64, Duration>,
    now: Instant,
    fade_in: u8,
    ghosts: &[(String, i32, Instant)],
    out_rows: &mut Vec<(u64, String, i32)>,
) -> usize {
    draw_card_dim(
        surface,
        style,
        card,
        elapsed,
        review_window,
        255,
        motion,
        now,
        fade_in,
        ghosts,
        out_rows,
    )
}

/// 用矩形行拼出圆角矩形：中间整段填充，四个圆角逐行按圆弧内缩。
fn rounded_fill(
    surface: &mut Surface,
    [left, top, right, bottom]: [i32; 4],
    color: [u8; 4],
    radius: i32,
) {
    let radius = radius
        .min((bottom - top) / 2)
        .min((right - left) / 2)
        .max(0);
    if radius <= 0 {
        surface.fill([left, top, right, bottom], color);
        return;
    }
    for row in 0..radius {
        let dy = f64::from(radius - row) - 0.5;
        let span = f64::from(radius) * f64::from(radius) - dy * dy;
        let inset = (f64::from(radius) - span.max(0.0).sqrt()).round() as i32;
        surface.fill(
            [left + inset, top + row, right - inset, top + row + 1],
            color,
        );
        surface.fill(
            [left + inset, bottom - row - 1, right - inset, bottom - row],
            color,
        );
    }
    surface.fill([left, top + radius, right, bottom - radius], color);
}

/// 画卡片；`dim` 是整体亮度上限（255 为满亮），退出动画用它整体淡出。
fn draw_card_dim(
    surface: &mut Surface,
    style: HudPanel,
    card: &PoliceCard,
    _elapsed: Duration,
    _review_window: Duration,
    dim: u8,
    motion: &std::collections::HashMap<u64, Duration>,
    now: Instant,
    fade_in: u8,
    ghosts: &[(String, i32, Instant)],
    out_rows: &mut Vec<(u64, String, i32)>,
) -> usize {
    let dim = (u16::from(dim) * u16::from(fade_in) / 255) as u8;
    let [width, height] = surface.size();
    let layout = CardLayout::measure(surface, style, card);
    let padding = layout.padding;
    let right = width - padding;
    let bottom = layout.height().min(height);
    let pages = layout.pages(bottom);
    let page = 0;
    // 方案 V2 §8.2 的调色板（sRGB 十六进制）。只有当用户在外观页改过颜色时，
    // `InkStyle::police_ink` 才改用用户颜色；否则一律走 §8.3 的 RGB→BGRA 边界，
    // 不再把 RGB 常量直接塞进按 BGR 解释的接口（D07）。
    const TEXT_PRIMARY: [u8; 3] = [0xF1, 0xF2, 0xF4];
    const TEXT_SECONDARY: [u8; 3] = [0xB0, 0xB4, 0xBB];
    const TEXT_UNCERTAIN: [u8; 3] = [0xBF, 0xC4, 0xCC];
    const THREAT_CONFIRMED: [u8; 3] = [0xFF, 0x8B, 0x85];
    const STATUS_SEARCH: [u8; 3] = [0xE8, 0xB6, 0x6A];
    const STATUS_VISUAL: [u8; 3] = [0xFF, 0xFF, 0xFF];
    const POLICE_ACTION: [u8; 3] = [0xA9, 0xC8, 0xDC];
    const BACKGROUND: [u8; 3] = [0x12, 0x12, 0x14];
    let danger = card.fields.iter().any(|field| {
        field.kind == CardFieldKind::Threat
            && (field.value.contains("确认持械") || field.value.contains("重武器"))
    });
    let title_ink: [u8; 3] = if danger {
        THREAT_CONFIRMED
    } else if card.lost {
        STATUS_SEARCH
    } else {
        STATUS_VISUAL
    };
    let body = scale_alpha(style.paint.body.police_ink(TEXT_PRIMARY, 255), dim);
    let meta = scale_alpha(style.paint.body.police_ink(TEXT_SECONDARY, 191), dim);
    let title = scale_alpha(style.paint.body.police_ink(title_ink, 255), dim);
    let prefix = scale_alpha(style.paint.prefix.police_ink(POLICE_ACTION, 232), dim);
    let muted = scale_alpha(style.paint.body.police_ink(TEXT_UNCERTAIN, 255), dim);
    // §8.1：背景 #121214、62% 不透明（158/255），圆角 4px。
    let background = scale_alpha(style.paint.prefix.police_ink(BACKGROUND, 158), dim);
    let radius = (style.font_size * 4 / 15).max(2);
    rounded_fill(surface, [0, 0, width, bottom], background, radius);

    let title_end = (padding + layout.heading.height).min(bottom);
    layout.heading.draw(
        surface,
        [padding, padding, right, title_end],
        [layout.title_size, style.secondary_size],
        true,
        [title, meta, muted],
        layout.gap,
    );
    if layout.heading.height > 0 && !layout.rows.is_empty() {
        let y = (title_end + layout.gap).min(bottom - 1);
        surface.fill(
            [padding, y, right, y + 1],
            scale_alpha(style.paint.body.police_ink(title_ink, 90), dim),
        );
    }
    let footer = if pages.len() > 1 {
        layout.footer_height + layout.gap
    } else {
        0
    };
    let limit = bottom - padding - footer;
    let mut top = layout.rows_top();
    let mut previous = None;
    for row in &layout.rows[pages[page].clone()] {
        let text = row_text(row);
        if !text.is_empty()
            && !out_rows
                .iter()
                .any(|(revision, _, _)| *revision == row.revision)
        {
            out_rows.push((row.revision, text, top));
        }
        top += layout.before_row(row.section, previous);
        let end = (top + row.body.height()).min(limit);
        if end <= top {
            break;
        }
        let offset = if row.label { layout.label_column } else { 0 };
        if row.label {
            // 段名画在缩进列里：基线跟着正文首行走，高度给足，别把下半截切掉。
            // （原来高度只有 `label_size`，中文的上下伸展比字号高，底部会被裁掉。）
            let label_top = top + (style.font_size - layout.label_size).max(0) * 88 / 100;
            let label_bottom = (label_top + layout.label_size * 5 / 4).min(end);
            surface.text(
                &layout.labels[row.section],
                [
                    padding,
                    label_top,
                    padding + offset - layout.line_gap,
                    label_bottom,
                ],
                layout.label_size,
                true,
                LEFT | SINGLE,
                prefix,
            );
        }
        // 新增事实：对应文字在 150ms 内淡入（需求 §8 表）。
        let appear = match motion.get(&row.revision) {
            Some(age) => {
                let span = CARD_APPEAR.as_millis() as u32;
                let done = age.as_millis().min(span as u128) as u32;
                (255u32 * done / span) as u8
            }
            None => 255,
        };
        // 刚出现/刚改写的片段亮一档，700ms 内线性回落，之后与普通行同亮度。
        let fade = match motion.get(&row.revision) {
            Some(age) if *age < CARD_HIGHLIGHT => {
                let span = CARD_HIGHLIGHT.as_millis() as u32;
                let left = span.saturating_sub(age.as_millis() as u32);
                let base = (u16::from(row_fade(row.age)) * u16::from(appear) / 255) as u8;
                base.saturating_add((60 * left / span) as u8)
            }
            _ => (u16::from(row_fade(row.age)) * u16::from(appear) / 255) as u8,
        };
        match &row.body {
            CardBody::Line(value) => value.draw(
                surface,
                [padding + offset, top, right, end],
                [style.font_size, style.secondary_size],
                false,
                [
                    scale_alpha(body, fade),
                    scale_alpha(meta, fade),
                    scale_alpha(muted, fade),
                ],
                layout.gap,
            ),
        }
        previous = Some(row.section);
        top = end;
    }
    // 需求 §7.7：被删除的事实在原位淡出，而不是瞬间消失。
    for (text, y, since) in ghosts {
        let age = now.saturating_duration_since(*since);
        let fade = CARD_EXIT_FADE.saturating_sub(age);
        if fade.is_zero() {
            continue;
        }
        let ratio = fade.as_secs_f32() / CARD_EXIT_FADE.as_secs_f32();
        let alpha = (255.0 * ratio) as u8;
        surface.text(
            &encode(text),
            [padding, *y, right, (*y + style.font_size).min(limit)],
            style.font_size,
            false,
            LEFT | SINGLE,
            scale_alpha(body, alpha),
        );
    }
    if footer > 0 {
        // 不自动翻页：高度不够时把剩下的情报折叠成一句「还有 N 条」，绝不静默丢弃。
        let shown = pages[page].len();
        let remaining = layout.rows.len().saturating_sub(shown);
        surface.text(
            &encode(&format!("还有 {remaining} 条")),
            [padding, limit + layout.gap, right, bottom - padding],
            style.secondary_size,
            false,
            LEFT | SINGLE,
            meta,
        );
    }
    pages.len()
}

/// Renders the layout editor's sample content with the same painter as the HUD.
#[derive(Default)]
pub struct PreviewPainter {
    panels: [Option<PreviewFrame>; Module::ALL.len()],
}

struct PreviewFrame {
    surface: Surface,
}

impl PreviewPainter {
    pub fn clear(&mut self) {
        self.panels = Default::default();
    }

    pub fn draw(
        &mut self,
        target: HDC,
        module: Module,
        [x, y, width, height]: [i32; 4],
        mut panel: HudPanel,
        settings: &Settings,
        layout: Option<&HudLayout>,
    ) {
        if width < 1 || height < 1 {
            return;
        }
        let Some(index) = Module::ALL.iter().position(|&current| current == module) else {
            return;
        };
        let cache = &mut self.panels[index];
        if cache
            .as_ref()
            .is_none_or(|frame| frame.surface.size() != [width, height])
        {
            let Ok(mut surface) = Surface::new(width, height) else {
                return;
            };
            let ratio = f64::from(height) / f64::from(panel.bounds[3]);
            let scale = |size| (f64::from(size) * ratio).round() as i32;
            panel.font_size = scale(panel.font_size).max(1);
            panel.prefix_size = scale(panel.prefix_size).max(1);
            panel.secondary_size = scale(panel.secondary_size).max(1);
            panel.heading_size = scale(panel.heading_size).max(1);
            panel.letter_spacing = scale(panel.letter_spacing);
            panel.top_inset = panel.top_inset.map(scale);
            panel.set_preview_height(height);
            surface.set_font_family(settings.subtitle_styles.blocks.get(module).font_family());
            surface.set_letter_spacing(panel.letter_spacing);
            draw_sample(&mut surface, panel, module, settings, layout);
            *cache = Some(PreviewFrame { surface });
        }
        if let Some(frame) = cache {
            frame.surface.blit(target, x, y);
        }
    }
}

fn sample_caption(text: &str, original: &str, speaker: &str) -> Caption {
    Caption {
        audio_id: String::new(),
        podcast: false,
        cue: crate::radio::Cue {
            start: 0.0,
            end: 4.0,
            source: original.into(),
            translation: text.into(),
            speaker: speaker.into(),
        },
    }
}

fn draw_sample(
    surface: &mut Surface,
    panel: HudPanel,
    module: Module,
    settings: &Settings,
    layout: Option<&HudLayout>,
) {
    match module {
        Module::Dialogue => draw_caption(
            surface,
            panel,
            &sample_caption(
                "滨海路车多，出发前记得看看路况。",
                "Check traffic before taking the coast road.",
                "",
            ),
            settings.channel_display(Channel::Radio),
            module,
        ),
        Module::Npc => draw_caption(
            surface,
            panel,
            &sample_caption(
                "便利店就在前面那个路口。",
                "The store is at the next corner.",
                "",
            ),
            settings.channel_display(Channel::Npc),
            module,
        ),
        Module::PoliceRadio => {
            let first = sample_caption(
                "各单位注意，最后位置在旧码头。",
                "All units, last seen at the old pier.",
                "dispatch",
            );
            let display = settings.channel_display(Channel::Police);
            if settings.subtitle_styles.police_feed == PoliceFeedMode::Recent {
                let second =
                    sample_caption("地面单位正在接近。", "Ground unit approaching.", "officer");
                let third = sample_caption(
                    "空中单位已抵达搜索区。",
                    "Air unit over the search area.",
                    "heli",
                );
                let broadcasts = [third, second, first];
                let _ = draw_broadcasts(
                    surface,
                    panel,
                    broadcasts.iter().map(|caption| (caption, 0, 0)),
                    display,
                    1.0,
                    None,
                );
            } else {
                draw_caption(surface, panel, &first, display, module);
            }
        }
        Module::PoliceStatus => {
            let suspect = CardSubject {
                id: "suspect_a".into(),
                label: "嫌疑人 A".into(),
            };
            let fields = [
                (
                    CardFieldKind::Location,
                    "最后目击 · 旧码头（目击者）",
                    5,
                    None,
                ),
                (CardFieldKind::Mobility, "蓝色轿车", 5, None),
                (
                    CardFieldKind::PoliceLocation,
                    "警方搜寻范围 · 港区",
                    10,
                    None,
                ),
                (CardFieldKind::Support, "空中一号 · 已到场", 0, None),
                (
                    CardFieldKind::Appearance,
                    "短发 · 中等身材",
                    15,
                    Some(&suspect),
                ),
                (
                    CardFieldKind::Clothing,
                    "上装 · 灰色夹克",
                    15,
                    Some(&suspect),
                ),
            ];
            let card = PoliceCard {
                heading: "警方跟丢目标 · 正在搜寻".into(),
                heading_age: Some(0),
                fields: fields
                    .into_iter()
                    .map(|(kind, value, age, subject)| CardField {
                        kind,
                        value: value.into(),
                        age: Some(age),
                        subject: subject.cloned(),
                        observed_at_us: i64::from(30 - age) * 1_000_000,
                        reported: false,
                        muted: false,
                        stale: false,
                        slot: String::new(),
                    })
                    .collect(),
                stars: Some(3),
                lost: true,
                reported: false,
            };
            draw_card(
                surface,
                panel,
                &card,
                Duration::ZERO,
                card_review_window(settings.subtitle_styles.police_idle_seconds()),
                &std::collections::HashMap::new(),
                Instant::now(),
                255,
                &[],
                &mut Vec::new(),
            );
        }
        Module::Lyrics => {
            let cues = [
                sample_caption("路灯在身后亮起", "The streetlights come on", "").cue,
                sample_caption("沿着海岸走到天亮", "Follow the coast until dawn", "").cue,
                sample_caption("风还没停", "The wind keeps blowing", "").cue,
            ];
            let song = std::sync::Arc::new(crate::radio::Song {
                id: String::new(),
                title: "沿海夜路".into(),
                artist: "示例歌手".into(),
                cues: cues.to_vec().into(),
            });
            let mode = settings.subtitle_styles.lyrics_mode(layout);
            let now = Instant::now();
            let mut view = lyrics_view::View::default();
            view.update(
                now,
                Some(crate::radio::Lyrics {
                    song,
                    index: 1,
                    active: true,
                    show_neighbors: true,
                    progress: Some(55),
                }),
                mode,
                false,
            );
            view.draw(
                surface,
                panel,
                settings.channel_display(Channel::Music),
                mode,
                now,
                true,
            );
        }
    }
}
