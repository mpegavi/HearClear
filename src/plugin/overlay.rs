use super::{
    alpha::{InlineLine, Surface, LEFT, MIDDLE, SINGLE, WRAP},
    lyrics_view, record, Display, Hud, LiveControls, Settings,
};
use crate::{
    hotkey::{KeyPress, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    police_status::{CardField, CardFieldKind},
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
    obstacles.push([x + width / 10, y + height * 76 / 100, width * 8 / 10, height * 10 / 100]);
    obstacles.extend(alert.map(|panel| panel.bounds));
    let mut result = Module::ALL.map(|module| {
        let block = settings.subtitle_styles.blocks.get(module);
        let imported = layout.is_some() && (module != Module::Lyrics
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
    panel.bounds = [x + (width - banner_width) / 2, y + height / 22, banner_width, banner_height];
    panel.top_inset = Some(0);
    panel
}

struct CaptionWindow {
    hwnd: HWND,
    surface: Option<Surface>,
    caption: Option<Caption>,
    companion: Option<Caption>,
    police_broadcasts: Vec<Caption>,
    broadcast_slide: Option<BroadcastSlide>,
    card: Option<PoliceCard>,
    card_since: Option<Instant>,
    card_page: usize,
    panel: Option<HudPanel>,
    visible: bool,
}

struct BroadcastSlide {
    started: Instant,
    entered: usize,
    leaving: Option<Caption>,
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
            card: None,
            card_since: None,
            card_page: 0,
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
            && self.surface.as_ref().is_some_and(|surface| surface.font_family() == font_family)
        {
            return;
        }
        let width = panel.bounds[2];
        if self.surface.as_ref().is_none_or(|surface| surface.size()[0] != width) {
            let Ok(surface) = Surface::new(width, 1) else { return };
            self.surface = Some(surface);
        }
        let Some(surface) = &mut self.surface else { return };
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
        let changed = self.caption != caption || self.companion != companion || !self.police_broadcasts.is_empty();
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
                            + edge + style.top_inset.unwrap_or(edge).max(3)
                    });
                }
                let lines = [companion.as_ref(), caption.as_ref()];
                let rows: i32 = lines.into_iter().flatten()
                    .map(|caption| DialogueRows::measure(surface, caption, display, kind, style).height())
                    .sum();
                let edge = caption_edge(style.font_size);
                rows + edge + style.top_inset.unwrap_or(edge).max(3)
                    + if companion.is_some() && caption.is_some() { edge } else { 0 }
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
        broadcasts: Vec<Caption>,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        animate: bool,
        now: Instant,
    ) {
        let changed = self.caption.take().is_some() || self.police_broadcasts != broadcasts;
        let was_animating = self.broadcast_slide.is_some();
        if !animate || broadcasts.is_empty() || panel.is_none() {
            self.broadcast_slide = None;
        } else if !self.police_broadcasts.is_empty()
            && broadcasts.first() != self.police_broadcasts.first()
        {
            let entered = self.police_broadcasts.first()
                .and_then(|old| broadcasts.iter().position(|caption| caption == old))
                .unwrap_or(1).clamp(1, 3);
            let leaving = self.police_broadcasts.last()
                .filter(|old| !broadcasts.contains(old)).cloned();
            self.broadcast_slide = Some(BroadcastSlide { started: now, entered, leaving });
        }
        let mut easing = (0, 0.0);
        let mut outgoing = None;
        if let Some(slide) = &self.broadcast_slide {
            let elapsed = now.saturating_duration_since(slide.started);
            if elapsed >= POLICE_SCROLL_DURATION {
                self.broadcast_slide = None;
            } else {
                let time = elapsed.as_secs_f64() / POLICE_SCROLL_DURATION.as_secs_f64();
                easing = (slide.entered, (1.0 - time).powi(3));
                outgoing = slide.leaving.clone();
            }
        }
        let extended = outgoing.map(|caption| {
            let mut captions = broadcasts.clone();
            captions.push(caption);
            captions
        });
        self.render(
            panel.filter(|_| !broadcasts.is_empty()),
            font_family,
            changed || modified || was_animating || self.broadcast_slide.is_some(),
            |surface, style| draw_broadcasts(surface, style, extended.as_deref().unwrap_or(&broadcasts), display, easing),
        );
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
    ) {
        let page = if card.is_some() && panel.is_some() {
            let since = *self.card_since.get_or_insert(now);
            (now.saturating_duration_since(since).as_secs() / 7) as usize
        } else {
            self.card_since = None;
            0
        };
        let changed = card != self.card || page != self.card_page;
        self.render_content(
            panel.filter(|_| card.is_some()),
            font_family,
            changed,
            |surface, style| {
                card.as_ref()
                    .map_or(0, |card| card_height(surface, style, card))
            },
            |surface, style| {
                if let Some(card) = &card {
                    draw_card(surface, style, card, page);
                }
            },
        );
        if changed {
            self.card = card;
            self.card_page = page;
        }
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
                        if line.as_ref().is_some_and(|caption| lyric_duplicate(lyrics, caption)) {
                            *line = None;
                        }
                    }
                }
            }
            let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout.as_ref());
            let animate = lyrics_mode == LyricsMode::Scroll && allow_motion && !settings.steady_lyrics;
            let tick = self.lyrics.update(now, hud.lyrics, lyrics_mode, animate);
            let police_mode = settings.subtitle_styles.police_display;
            let recent = settings.subtitle_styles.police_feed == PoliceFeedMode::Recent;
            let has_caption = |channel: Channel| {
                hud.captions[channel as usize].is_some() || hud.companions[channel as usize].is_some()
            };
            let active = [
                visible_channels.radio && has_caption(Channel::Radio),
                visible_channels.music && self.lyrics.visible(lyrics_mode),
                visible_channels.npc && has_caption(Channel::Npc),
                visible_channels.police && police_mode.shows_radio() && if recent {
                    hud.police_broadcasts.iter().any(|entry| now < entry.show_until)
                } else { has_caption(Channel::Police) },
                visible_channels.police && police_mode.shows_card() && hud.police.is_some(),
            ];
            let alert_field = hud.police.as_ref().and_then(|card| {
                card.fields.iter().find(|field| field.kind == CardFieldKind::Event && field.age.is_some_and(|age| age < 10))
            }).cloned();
            let notice_panel = active_bounds.filter(|_| active[4] && alert_field.is_some())
                .map(|bounds| alert_panel(bounds, &settings));
            let [radio_panel, lyrics_panel, npc_panel, broadcast_panel, card_panel] = active_bounds
                .map(|viewport| {
                    let inputs = LayoutInputs { viewport, visible: active, alert: notice_panel };
                    if last_layout.as_ref().is_none_or(|(previous, _)| *previous != inputs) {
                        let panels = compose_panels(viewport, &settings, layout.as_ref(), active, notice_panel);
                        last_layout = Some((inputs, panels));
                    }
                    last_layout.as_ref().map_or_else(PanelLayout::default, |(_, panels)| *panels)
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
                    let broadcasts = hud.police_broadcasts.iter()
                        .filter(|entry| panel.is_some() && now < entry.show_until)
                        .take(usize::from(settings.subtitle_styles.recent_police_lines()))
                        .map(|entry| entry.text.clone())
                        .collect();
                    window.broadcasts(broadcasts, panel, family, displays[index], modified, allow_motion, now);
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
            self.police_alert.card(
                alert_field.as_ref().map(|field| PoliceCard { heading: field.value.clone(), heading_age: None, fields: Vec::new() }),
                notice_panel,
                police_font,
                now,
            );
            if self.police_alert.visible {
                if let (Some(card), Some(field)) = (hud.police.as_mut(), alert_field.as_ref()) {
                    card.fields.retain(|entry| entry != field);
                }
                if hud.police.as_ref().is_some_and(|card| card.fields.is_empty() && card.heading == "警情动态") {
                    hud.police = None;
                }
            }
            self.police_card.card(
                hud.police,
                card_panel,
                police_font,
                now,
            );
            let view = &mut self.lyrics;
            let index = Channel::Music as usize;
            self.lyrics_window.render(
                lyrics_panel.filter(|_| view.visible(lyrics_mode)),
                settings.subtitle_styles.blocks.lyrics.font_family(),
                tick || last_displays[index] != displays[index]
                    || last_lyrics_mode != Some(lyrics_mode) || last_lyric_animation != animate,
                |surface, style| view.draw(surface, style, displays[index], lyrics_mode, now, animate),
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
                            police: self.windows[2].visible || self.police_card.visible || self.police_alert.visible,
                        },
                    };
                    let viewport = foreground.map(|[_, _, w, h]| [w, h]).or(report.viewport);
                    let previous = (report.channels, report.hud, report.viewport);
                    let updated = (hud.status, Some(display), viewport);
                    if previous != updated {
                        (report.channels, report.hud, report.viewport) = updated;
                        if let Err(error) = report.write(directory) {
                            (report.channels, report.hud, report.viewport) = previous;
                            record(log, &format!("HearClear status could not be saved: {error}"));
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
    let top = style.top_inset.unwrap_or((height - primary.height() - companion.height() - 2 * edge).max(edge)).max(3);
    if top + companion.height() + edge + primary.height() <= height {
        companion.draw(surface, top, top + companion.height(), style);
        let top = top + companion.height() + edge;
        primary.draw(surface, top, top + primary.height(), style);
    } else {
        let top = style.top_inset.unwrap_or((height - primary.height() - edge).max(available_top)).max(3);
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
        let available = (style.content_height_limit() - edge - style.top_inset.unwrap_or(edge).max(3)).max(1);
        let measure_primary = |surface: &mut Surface, size: i32| {
            let prefix_size = (style.prefix_size * size / preferred).clamp(1, (width / 5).max(1));
            let first = (style.paint.prefix.opacity != 0 && !primary.is_empty()).then(|| {
                let prefix_width = surface.text_width(&label, prefix_size, false);
                let prefix_height = surface.measure(&label, width, prefix_size, false, SINGLE);
                InlineLine::measure(surface, &primary, width, size, false, [prefix_width, prefix_height], 0)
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
        for smaller in [(preferred * 5 / 6).max(min), min] {
            if body_height <= available || smaller >= font_size {
                break;
            }
            font_size = smaller;
            (first, body_height, prefix_size) = measure_primary(surface, font_size);
        }
        let original_size = (font_size * 4 / 5).max(9).min(font_size);
        let original_height = if !original.is_empty() {
            surface.with_original(|surface| {
                let remaining = (available - body_height).max(0);
                let line = surface.measure(&original, width, original_size, false, SINGLE);
                if remaining >= line {
                    surface.measure(&original, width, original_size, false, LEFT | WRAP).min(remaining)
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
                surface.text(&self.original, [edge, body_end, right, bottom.min(body_end + self.original_height)],
                    self.original_size, false, LEFT | WRAP, body.bgra(ORIGINAL, 220));
            });
        }
    }
}

fn draw_broadcasts(
    surface: &mut Surface,
    style: HudPanel,
    broadcasts: &[Caption],
    display: Display,
    slide: (usize, f64),
) {
    let height = surface.size()[1];
    let gap = (style.font_size / 3).max(4);
    let top_edge = style.top_inset.unwrap_or(gap).max(3);
    let bottom_edge = height - gap;
    let available = (bottom_edge - top_edge).max(1);
    let rows: Vec<_> = broadcasts.iter().map(|caption| {
        BroadcastRow::measure(surface, caption, display, style)
    }).collect();
    let span: i32 = rows.iter().take(slide.0).map(|row| row.height().min(available) + gap).sum();
    let mut bottom = bottom_edge + (f64::from(span) * slide.1).round() as i32;
    surface.with_vertical_text_clip([top_edge, bottom_edge], |surface| {
        for (index, row) in rows.iter().enumerate() {
            if bottom <= top_edge {
                break;
            }
            let top = bottom - row.height().min(available);
            if top < bottom_edge {
                row.draw(surface, top, bottom, style, index == 0);
            }
            bottom = top - gap;
        }
    });
}

struct BroadcastRow {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    accent: [u8; 3],
    prefix_size: i32,
    first: Option<InlineLine>,
    main_height: i32,
    original_height: i32,
}

impl BroadcastRow {
    fn measure(surface: &mut Surface, caption: &Caption, display: Display, style: HudPanel) -> Self {
        let (primary, original) = caption_text(caption, display);
        let (speaker, accent) = police_label(&caption.cue.speaker);
        let label = encode(&format!("{speaker}："));
        let edge = caption_edge(style.font_size);
        let width = (surface.size()[0] - 2 * edge).max(1);
        let prefix_size = style.prefix_size.min((width / 5).max(1));
        let first = (style.paint.prefix.opacity != 0 && !primary.is_empty()).then(|| {
            let lead_width = surface.text_width(&label, prefix_size, true).min(width / 2);
            let lead_height = surface.measure(&label, width, prefix_size, true, SINGLE);
            InlineLine::measure(surface, &primary, width, style.font_size, false,
                [lead_width, lead_height], 0)
        });
        let main_height = first.as_ref().map_or_else(
            || surface.measure(&primary, width, style.font_size, false, LEFT | WRAP),
            InlineLine::height,
        );
        let original_height = surface.with_original(|surface| {
            surface.measure(&original, width, style.secondary_size, false, LEFT | WRAP)
        });
        Self { primary, original, label, accent, prefix_size, first, main_height, original_height }
    }

    fn height(&self) -> i32 {
        self.main_height + self.original_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, latest: bool) {
        let edge = caption_edge(style.font_size);
        let [prefix, body] = [style.paint.prefix, style.paint.body];
        let right = surface.size()[0] - edge;
        let split = (top + self.main_height).min(bottom);
        let opacity = if latest { 255 } else { 190 };
        let ink = body.bgra(WHITE, opacity);
        if let Some(first) = &self.first {
            let [label, line, rest] = first.left_bounds([edge, top, right, split]);
            surface.text(&self.label, label, self.prefix_size, true, LEFT | SINGLE | MIDDLE,
                prefix.bgra(self.accent, opacity));
            surface.text(&self.primary[..first.first_end], line, style.font_size, false,
                LEFT | SINGLE | MIDDLE, ink);
            surface.text(&self.primary[first.rest_start..], rest, style.font_size, false,
                LEFT | WRAP, ink);
        } else {
            surface.text(&self.primary, [edge, top, right, split], style.font_size, false,
                LEFT | WRAP, ink);
        }
        surface.with_original(|surface| {
            surface.text(&self.original, [edge, split, right, bottom], style.secondary_size,
                false, LEFT | WRAP, body.bgra(ORIGINAL, opacity.min(215)));
        });
    }
}

fn police_label(speaker: &str) -> (&str, [u8; 3]) {
    let speaker = speaker.trim();
    let role = speaker.to_ascii_lowercase();
    if role.contains("heli") || role.contains("air") || speaker.contains("空中") {
        ("空中支援", [222, 209, 140])
    } else if role.contains("dispatch") || speaker.contains("调度") || speaker.contains("調度") {
        ("调度中心", AMBER)
    } else if role.contains("unit") || role.contains("officer") || role == "police_radio"
        || speaker.contains("警员") || speaker.contains("警員") || speaker.contains("警官")
    {
        ("地面警员", [241, 188, 142])
    } else if speaker.is_empty() {
        ("警用频道", AMBER)
    } else {
        (speaker, AMBER)
    }
}

fn card_field_label(kind: CardFieldKind) -> &'static str {
    match kind {
        CardFieldKind::Event => "警讯",
        CardFieldKind::Phase => "阶段",
        CardFieldKind::Visual => "目视",
        CardFieldKind::Search => "搜寻",
        CardFieldKind::Mobility => "移动",
        CardFieldKind::Location => "位置",
        CardFieldKind::Suspects => "嫌疑人",
        CardFieldKind::Appearance => "外观",
        CardFieldKind::Clothing => "衣着",
        CardFieldKind::Threat => "威胁",
        CardFieldKind::Tracker => "追踪",
        CardFieldKind::Support => "支援",
    }
}

fn age_label(seconds: u32) -> String {
    match seconds {
        0 => "刚刚".into(),
        1..=59 => format!("{seconds} 秒前"),
        60..=5999 => format!("{} 分钟前", seconds / 60),
        _ => "99 分钟以上".into(),
    }
}

struct CardText {
    text: Vec<u16>,
    age: Vec<u16>,
    text_height: i32,
    height: i32,
    age_column: i32,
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
        }
    }

    fn draw(
        &self,
        surface: &mut Surface,
        [left, top, right, bottom]: [i32; 4],
        [font, age_size]: [i32; 2],
        bold: bool,
        [text_ink, age_ink]: [[u8; 4]; 2],
        gap: i32,
    ) {
        let text_right = right - self.age_column;
        let text_bottom = bottom.min(top + self.text_height);
        surface.text(
            &self.text,
            [left, top, text_right, text_bottom],
            font,
            bold,
            LEFT | WRAP,
            text_ink,
        );
        let age_bounds = if self.age_column == 0 {
            [left, text_bottom, right, bottom]
        } else {
            [text_right + gap, top, right, bottom]
        };
        surface.text(
            &self.age,
            age_bounds,
            age_size,
            false,
            LEFT | SINGLE,
            age_ink,
        );
    }
}

struct CardRow {
    kind: CardFieldKind,
    value: CardText,
    height: i32,
    leading: i32,
}

struct CardLayout {
    heading: CardText,
    rows: Vec<CardRow>,
    padding: i32,
    gap: i32,
    title_size: i32,
    label_size: i32,
    label_width: i32,
    footer_height: i32,
}

impl CardLayout {
    fn measure(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> Self {
        let width = surface.size()[0];
        let font = style.font_size;
        let padding = (font / 2).max(6).min((width / 8).max(1));
        let gap = (font / 4).max(3);
        let content_width = (width - 2 * padding).max(1);
        let label_size = style.prefix_size.min((content_width / 9).max(1));
        let label_width = if style.paint.prefix.opacity == 0 || card.fields.is_empty() {
            0
        } else {
            card.fields
                .iter()
                .map(|field| {
                    surface.text_width(&encode(card_field_label(field.kind)), label_size, true)
                })
                .max()
                .unwrap_or(0)
                .min(content_width / 3)
                + gap
        };
        let value_width = (content_width - label_width).max(1);
        let age_size = style.secondary_size;
        let typical_age = surface.text_width(&encode("99 分钟以上"), age_size, false) + gap;
        let age_column = |available: i32, minimum: i32| {
            if available - typical_age >= minimum {
                typical_age
            } else {
                0
            }
        };
        let title_size = (font + font / 7).min((content_width / 5).max(1));
        let title = if style.paint.body.opacity == 0 {
            ""
        } else {
            &card.heading
        };
        let heading = CardText::measure(
            surface,
            title,
            card.heading_age.filter(|_| !title.is_empty()),
            content_width,
            [title_size, age_size],
            true,
            age_column(content_width, title_size * 6),
        );
        let mut previous = None;
        let rows = card
            .fields
            .iter()
            .map(|field| {
                let leading = if previous == Some(field.kind) {
                    (gap / 2).max(2)
                } else {
                    gap
                };
                let label_height = if label_width > 0 {
                    surface.measure(
                        &encode(card_field_label(field.kind)),
                        label_width,
                        label_size,
                        true,
                        LEFT | SINGLE,
                    )
                } else {
                    0
                };
                previous = Some(field.kind);
                let value = CardText::measure(
                    surface,
                    &field.value,
                    field.age,
                    value_width,
                    [font, age_size],
                    false,
                    age_column(value_width, font * 6),
                );
                let height = value.height.max(label_height);
                CardRow {
                    kind: field.kind,
                    value,
                    height,
                    leading,
                }
            })
            .collect();
        let footer_height = surface.measure(
            &encode("1/1"),
            content_width,
            age_size,
            false,
            LEFT | SINGLE,
        );
        Self {
            heading,
            rows,
            padding,
            gap,
            title_size,
            label_size,
            label_width,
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

    fn height(&self) -> i32 {
        self.rows_top()
            + self.padding
            + self
                .rows
                .iter()
                .enumerate()
                .map(|(index, row)| row.height + if index == 0 { 0 } else { row.leading })
                .sum::<i32>()
    }

    fn pages(&self, height: i32) -> Vec<std::ops::Range<usize>> {
        if self.height() <= height || self.rows.is_empty() {
            return vec![0..self.rows.len()];
        }
        let capacity =
            (height - self.rows_top() - self.footer_height - self.padding - self.gap).max(1);
        let (mut start, mut used) = (0, 0);
        let mut pages = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            let leading = if index == start { 0 } else { row.leading };
            if index != start && used + leading + row.height > capacity {
                pages.push(start..index);
                start = index;
                used = row.height;
            } else {
                used += leading + row.height;
            }
        }
        pages.push(start..self.rows.len());
        pages
    }
}

fn card_height(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> i32 {
    CardLayout::measure(surface, style, card).height()
}

fn draw_card(surface: &mut Surface, style: HudPanel, card: &PoliceCard, page: usize) {
    let [width, height] = surface.size();
    let layout = CardLayout::measure(surface, style, card);
    let padding = layout.padding;
    let right = width - padding;
    let bottom = layout.height().min(height);
    let pages = layout.pages(bottom);
    let page = page % pages.len();
    let body = style.paint.body.bgra(WHITE, 255);
    let meta = style.paint.body.bgra(ORIGINAL, 191);
    let title = style.paint.body.bgra(AMBER, 255);
    let prefix = style
        .paint
        .prefix
        .bgra(Module::PoliceStatus.default_inks()[0], 232);
    let background_alpha =
        style.paint.prefix.bgra(AMBER, 148)[3].max(style.paint.body.bgra(WHITE, 148)[3]);
    surface.fill([0, 0, width, bottom], [31, 25, 21, background_alpha]);

    let title_end = (padding + layout.heading.height).min(bottom);
    layout.heading.draw(
        surface,
        [padding, padding, right, title_end],
        [layout.title_size, style.secondary_size],
        true,
        [title, meta],
        layout.gap,
    );
    if layout.heading.height > 0 && !layout.rows.is_empty() {
        let y = (title_end + layout.gap).min(bottom - 1);
        surface.fill(
            [padding, y, right, y + 1],
            [112, 104, 94, background_alpha / 2],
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
        if previous.is_some() {
            top += row.leading;
        }
        let end = (top + row.height).min(limit);
        if end <= top {
            break;
        }
        if layout.label_width > 0 && previous != Some(row.kind) {
            surface.text(
                &encode(card_field_label(row.kind)),
                [padding, top, padding + layout.label_width - layout.gap, end],
                layout.label_size,
                true,
                LEFT | SINGLE,
                prefix,
            );
        }
        row.value.draw(
            surface,
            [padding + layout.label_width, top, right, end],
            [style.font_size, style.secondary_size],
            false,
            [body, meta],
            layout.gap,
        );
        previous = Some(row.kind);
        top = end;
    }
    if footer > 0 {
        surface.text(
            &encode(&format!("{}/{}", page + 1, pages.len())),
            [padding, limit + layout.gap, right, bottom - padding],
            style.secondary_size,
            false,
            LEFT | SINGLE,
            meta,
        );
    }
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
        if cache.as_ref().is_none_or(|frame| {
            frame.surface.size() != [width, height]
        }) {
            let Ok(mut surface) = Surface::new(width, height) else {
                return;
            };
            let ratio = f64::from(height) / f64::from(panel.bounds[3]);
            let scale = |size| (f64::from(size) * ratio).round() as i32;
            panel.font_size = scale(panel.font_size).max(1);
            panel.prefix_size = scale(panel.prefix_size).max(1);
            panel.secondary_size = scale(panel.secondary_size).max(1);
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
                let third = sample_caption("空中单位已抵达搜索区。", "Air unit over the search area.", "heli");
                draw_broadcasts(surface, panel, &[first, second, third], display, (0, 0.0));
            } else {
                draw_caption(surface, panel, &first, display, module);
            }
        }
        Module::PoliceStatus => {
            let card = PoliceCard {
                heading: "失去目视 · 正在搜寻".into(),
                heading_age: Some(0),
                fields: vec![
                    CardField {
                        kind: CardFieldKind::Mobility,
                        value: "蓝色轿车".into(),
                        age: Some(5),
                    },
                    CardField {
                        kind: CardFieldKind::Location,
                        value: "旧码头 · 目击者".into(),
                        age: Some(10),
                    },
                    CardField {
                        kind: CardFieldKind::Clothing,
                        value: "嫌疑人 A · 上装 · 灰色夹克".into(),
                        age: Some(10),
                    },
                    CardField {
                        kind: CardFieldKind::Tracker,
                        value: "载具 · 信号丢失".into(),
                        age: Some(15),
                    },
                    CardField {
                        kind: CardFieldKind::Support,
                        value: "空中一号 · 在途".into(),
                        age: Some(15),
                    },
                ],
            };
            draw_card(surface, panel, &card, 0);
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
