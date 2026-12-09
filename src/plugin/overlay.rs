use super::{
    alpha::{Glyph, Surface, CENTER, LEFT, SINGLE, WRAP},
    lyrics_view, record, Display, Hud, LiveControls, Settings,
};
use crate::{
    hotkey::{KeyPress, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    radio::{Caption, Channel, PoliceCard},
    runtime_status::{HudStatus, Report},
    Channels, LyricsMode, PoliceDisplay, PoliceFeedMode, Result,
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
const WHITE: [u8; 3] = [251, 251, 251];
const ORIGINAL: [u8; 3] = [208, 212, 215];
const AMBER: [u8; 3] = [123, 214, 245];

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

struct CaptionWindow {
    hwnd: HWND,
    surface: Option<Surface>,
    caption: Option<Caption>,
    police_broadcasts: Vec<Caption>,
    card: Option<PoliceCard>,
    panel: Option<HudPanel>,
    visible: bool,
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
            police_broadcasts: Vec::new(),
            card: None,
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
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        kind: Module,
    ) {
        let changed = self.caption != caption || !self.police_broadcasts.is_empty();
        self.police_broadcasts.clear();
        let panel = panel.filter(|_| caption.is_some());
        self.render_content(
            panel,
            font_family,
            changed || modified,
            |surface, style| {
                caption.as_ref().map_or(0, |caption| {
                    let rows = CaptionRows::measure(surface, caption, display, kind, style);
                    rows.height() + rows.edge + style.top_inset.unwrap_or(rows.edge).max(3)
                })
            },
            |surface, style| {
                if let Some(caption) = &caption {
                    draw_caption(surface, style, caption, display, kind);
                }
            },
        );
        if changed {
            self.caption = caption;
        }
    }

    fn broadcasts(
        &mut self,
        broadcasts: Vec<Caption>,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
    ) {
        let changed = self.caption.take().is_some() || self.police_broadcasts != broadcasts;
        self.render_content(
            panel.filter(|_| !broadcasts.is_empty()),
            font_family,
            changed || modified,
            |surface, style| {
                let gap = (style.font_size / 3).max(4);
                let rows: i32 = broadcasts
                    .iter()
                    .map(|caption| {
                        CaptionRows::measure(surface, caption, display, Module::PoliceRadio, style)
                            .height()
                    })
                    .sum();
                rows + gap * broadcasts.len() as i32 + style.top_inset.unwrap_or(gap).max(3)
            },
            |surface, style| draw_broadcasts(surface, style, &broadcasts, display),
        );
        if changed {
            self.police_broadcasts = broadcasts;
        }
    }

    fn card(&mut self, card: Option<PoliceCard>, panel: Option<HudPanel>, font_family: &str) {
        let changed = card != self.card;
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
                    draw_card(surface, style, card);
                }
            },
        );
        if changed {
            self.card = card;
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
        let lyrics_window = CaptionWindow::create(module)?;
        Ok(Self {
            windows,
            police_card,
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
                    let slot = &mut hud.captions[channel as usize];
                    if slot
                        .as_ref()
                        .is_some_and(|caption| lyric_duplicate(lyrics, caption))
                    {
                        *slot = None;
                    }
                }
            }
            let displays = Channel::ALL.map(|channel| settings.channel_display(channel));
            for ((channel, module), window) in [
                (Channel::Radio, Module::Dialogue),
                (Channel::Npc, Module::Npc),
                (Channel::Police, Module::PoliceRadio),
            ]
            .into_iter()
            .zip(&mut self.windows)
            {
                let panel = active_bounds
                    .filter(|_| visible_channels.enabled(channel))
                    .map(|bounds| place(module, bounds, &settings, layout.as_ref()));
                let index = channel as usize;
                let family = settings.subtitle_styles.blocks.get(module).font_family();
                let modified = last_displays[index] != displays[index];
                if channel == Channel::Police && settings.subtitle_styles.police_feed == PoliceFeedMode::Recent {
                    let broadcasts = hud.police_broadcasts.iter()
                        .filter(|entry| panel.is_some() && now < entry.show_until)
                        .map(|entry| entry.text.clone())
                        .collect();
                    window.broadcasts(broadcasts, panel, family, displays[index], modified);
                } else {
                    window.caption(
                        hud.captions[index].take(),
                        panel,
                        family,
                        displays[index],
                        modified,
                        module,
                    );
                }
            }
            let card_panel = active_bounds
                .filter(|_| {
                    visible_channels.police
                        && settings.subtitle_styles.police_display == PoliceDisplay::RadioAndCard
                })
                .map(|bounds| place(Module::PoliceStatus, bounds, &settings, layout.as_ref()));
            self.police_card.card(
                hud.police,
                card_panel,
                settings.subtitle_styles.blocks.police_status.font_family(),
            );
            let lyrics_panel = active_bounds
                .filter(|_| visible_channels.music)
                .map(|bounds| place(Module::Lyrics, bounds, &settings, layout.as_ref()));
            let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout.as_ref());
            let animate = lyrics_mode == LyricsMode::Scroll
                && lyrics_panel.is_some_and(|panel| {
                    panel.bounds[3] >= 7 * panel.font_size
                        && panel.bounds[2] >= 10 * panel.font_size
                })
                && allow_motion
                && !settings.steady_lyrics;
            let tick = self.lyrics.update(now, hud.lyrics, lyrics_mode, animate);
            let view = &mut self.lyrics;
            let index = Channel::Music as usize;
            self.lyrics_window.render(
                lyrics_panel.filter(|_| view.visible(lyrics_mode)),
                settings.subtitle_styles.blocks.lyrics.font_family(),
                tick || last_displays[index] != displays[index]
                    || last_lyrics_mode != Some(lyrics_mode),
                |surface, style| view.draw(surface, style, displays[index], lyrics_mode, now),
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
                            police: self.windows[2].visible || self.police_card.visible,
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

fn draw_caption(
    surface: &mut Surface,
    style: HudPanel,
    caption: &Caption,
    display: Display,
    kind: Module,
) {
    let rows = CaptionRows::measure(surface, caption, display, kind, style);
    let [_, height] = surface.size();
    let top = style
        .top_inset
        .unwrap_or_else(|| (height - rows.height() - rows.edge).max(rows.edge))
        .max(3);
    rows.draw(surface, top, (top + rows.height()).min(height), style, true);
}

fn draw_broadcasts(
    surface: &mut Surface,
    style: HudPanel,
    broadcasts: &[Caption],
    display: Display,
) {
    let [_, height] = surface.size();
    let gap = (style.font_size / 3).max(4);
    let mut top = style.top_inset.unwrap_or(gap).max(3);
    let mut available = height - top - gap * broadcasts.len() as i32;
    let rows: Vec<_> = broadcasts
        .iter()
        .map(|caption| CaptionRows::measure(surface, caption, display, Module::PoliceRadio, style))
        .collect();
    let fits = rows.iter().map(CaptionRows::height).sum::<i32>() <= available;
    for (index, row) in rows.iter().enumerate() {
        if available <= 0 {
            break;
        }
        let remaining = (broadcasts.len() - index) as i32;
        let budget = if fits {
            row.height()
        } else if index == 0 {
            available * 2 / (remaining + 1)
        } else {
            available / remaining
        };
        let used = row.height().min(budget);
        row.draw(surface, top, top + used, style, index == 0);
        top += used + gap;
        available -= used;
    }
}

struct CaptionRows {
    primary: Vec<u16>,
    original: Vec<u16>,
    badge: Vec<u16>,
    glyph: Glyph,
    accent: [u8; 3],
    edge: i32,
    flags: u32,
    main_height: i32,
    second_height: i32,
    badge_height: i32,
    badge_width: i32,
    police: bool,
}

impl CaptionRows {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        kind: Module,
        style: HudPanel,
    ) -> Self {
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
        let primary = encode(primary);
        let [width, _] = surface.size();
        let font = style.font_size;
        let edge = (font / 3).max(4);
        let row_width = (width - edge * 2).max(1);
        let police = kind == Module::PoliceRadio;
        let flags = (if police { LEFT } else { CENTER }) | WRAP;
        let main_height = surface.measure(&primary, row_width, font, true, flags);
        let second_height =
            surface.measure(&original, row_width, (font * 3 / 4).max(9), false, flags);
        let (label, glyph, accent) = match kind {
            Module::Npc => ("路人", Glyph::Person, [160, 222, 246]),
            Module::PoliceRadio => police_label(&caption.cue.speaker),
            _ => ("电台／播客", Glyph::Radio, [182, 155, 245]),
        };
        let badge = encode(label);
        let prefix = style.prefix_size;
        let (badge_width, badge_height) = if style.paint.prefix.opacity == 0 {
            (0, 0)
        } else {
            let height = surface
                .measure(&badge, row_width, prefix, true, LEFT | SINGLE)
                .max(prefix);
            let width = surface.text_width(&badge, prefix, true) + prefix + 3 * edge;
            (width.min(row_width), height + edge)
        };
        Self {
            primary,
            original,
            badge,
            glyph,
            accent,
            edge,
            flags,
            main_height,
            second_height,
            badge_height,
            badge_width,
            police,
        }
    }

    fn height(&self) -> i32 {
        self.badge_height + self.main_height + self.second_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, latest: bool) {
        let [width, _] = surface.size();
        let [prefix, body] = [style.paint.prefix, style.paint.body];
        let right = width - self.edge;
        let badge_end = (top + self.badge_height).min(bottom);
        let main_end = (badge_end + self.main_height).min(bottom);
        if self.police {
            surface.fill(
                [0, top, width, bottom],
                [25, 20, 17, body.bgra(WHITE, 88)[3]],
            );
        }
        if badge_end > top {
            let left = if self.police {
                self.edge
            } else {
                (width - self.badge_width) / 2
            };
            let size = style.prefix_size.min(badge_end - top);
            let icon_y = top + ((badge_end - top - size) / 2).max(0);
            let ink = prefix.bgra(self.accent, 255);
            if self.police {
                surface.fill(
                    [left, top, left + self.badge_width, badge_end],
                    [ink[0], ink[1], ink[2], prefix.bgra(self.accent, 36)[3]],
                );
            }
            surface.icon(self.glyph, [left + self.edge / 2, icon_y], size, ink);
            surface.text(
                &self.badge,
                [
                    left + size + self.edge,
                    top,
                    left + self.badge_width,
                    badge_end,
                ],
                style.prefix_size,
                true,
                LEFT | SINGLE | windows_sys::Win32::Graphics::Gdi::DT_VCENTER,
                ink,
            );
        }
        surface.text(
            &self.primary,
            [self.edge, badge_end, right, main_end],
            style.font_size,
            true,
            self.flags,
            body.bgra(
                if latest { WHITE } else { ORIGINAL },
                if latest { 255 } else { 205 },
            ),
        );
        surface.text(
            &self.original,
            [
                self.edge,
                main_end,
                right,
                (main_end + self.second_height).min(bottom),
            ],
            (style.font_size * 3 / 4).max(9),
            false,
            self.flags,
            body.bgra(ORIGINAL, 205),
        );
    }
}

fn police_label(speaker: &str) -> (&str, Glyph, [u8; 3]) {
    let speaker = speaker.trim();
    let role = speaker.to_ascii_lowercase();
    if role.contains("heli") || role.contains("air") || speaker.contains("空中") {
        ("空中支援", Glyph::Air, [222, 209, 140])
    } else if role.contains("dispatch") || speaker.contains("调度") || speaker.contains("調度")
    {
        ("调度中心", Glyph::Headset, AMBER)
    } else if role.contains("unit")
        || role.contains("officer")
        || role == "police_radio"
        || speaker.contains("警员")
        || speaker.contains("警員")
        || speaker.contains("警官")
    {
        ("地面警员", Glyph::Radio, [241, 188, 142])
    } else if speaker.is_empty() {
        ("警用频道", Glyph::Radio, AMBER)
    } else {
        (speaker, Glyph::Radio, AMBER)
    }
}

fn card_rows(
    surface: &mut Surface,
    font: i32,
    card: &PoliceCard,
) -> Vec<(Vec<u16>, i32, Option<Glyph>)> {
    let padding = (font * 2 / 3).max(6);
    card.lines
        .iter()
        .map(|line| {
            let glyph = if line.starts_with("通报地点") {
                Some(Glyph::Pin)
            } else if line.starts_with("移动方式") || line.starts_with("载具") {
                Some(Glyph::Car)
            } else if line.starts_with("嫌疑人特征") {
                Some(Glyph::Person)
            } else {
                None
            };
            let margin = glyph.map_or(0, |_| font + 4);
            let row_width = (surface.size()[0] - 2 * padding - margin).max(1);
            let text = encode(line);
            let height = surface.measure(&text, row_width, font, false, LEFT | WRAP);
            (text, height, glyph)
        })
        .collect()
}

fn card_heading(style: HudPanel) -> i32 {
    if style.paint.prefix.opacity == 0 {
        0
    } else {
        style.prefix_size * 3 / 2
    }
}

fn card_height(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> i32 {
    let font = style.font_size;
    let padding = (font * 2 / 3).max(6);
    let gap = (font / 4).max(2);
    2 * padding
        + card_heading(style)
        + card_rows(surface, font, card)
            .iter()
            .map(|(_, height, _)| *height + gap)
            .sum::<i32>()
}

fn draw_card(surface: &mut Surface, style: HudPanel, card: &PoliceCard) {
    let [width, height] = surface.size();
    let font = style.font_size;
    let padding = (font * 2 / 3).max(6);
    let gap = (font / 4).max(2);
    let title_height = card_heading(style);
    let rows = card_rows(surface, font, card);
    let bottom = (2 * padding + title_height + rows.iter().map(|(_, h, _)| *h + gap).sum::<i32>())
        .min(height);
    let prefix = style.paint.prefix.bgra(AMBER, 255);
    let body = style.paint.body.bgra(WHITE, 255);
    let background_alpha =
        style.paint.prefix.bgra(AMBER, 178)[3].max(style.paint.body.bgra(WHITE, 178)[3]);
    surface.fill([0, 0, width, bottom], [34, 29, 24, background_alpha]);
    if title_height > 0 {
        surface.icon(Glyph::Shield, [padding, padding], style.prefix_size, prefix);
        surface.text(
            &encode(card.title),
            [
                padding + style.prefix_size + gap,
                padding,
                width - padding,
                padding + title_height,
            ],
            style.prefix_size,
            true,
            LEFT | SINGLE,
            prefix,
        );
    }
    let mut top = padding + title_height + gap;
    for (line, line_height, glyph) in rows {
        let end = (top + line_height).min(bottom - padding);
        if end <= top {
            break;
        }
        let mut left = padding;
        if let Some(glyph) = glyph {
            surface.icon(
                glyph,
                [left, top],
                font.min(end - top),
                style.paint.body.bgra(AMBER, 220),
            );
            left += font + 4;
        }
        surface.text(
            &line,
            [left, top, width - padding, end],
            font,
            false,
            LEFT | WRAP,
            body,
        );
        top = end + gap;
    }
}

/// Renders the layout editor's sample content with the same painter as the HUD.
#[derive(Default)]
pub struct PreviewPainter {
    panels: [Option<Surface>; Module::ALL.len()],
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
            .is_none_or(|surface| surface.size() != [width, height])
        {
            let Ok(mut surface) = Surface::new(width, height) else {
                return;
            };
            let ratio = f64::from(height) / f64::from(panel.bounds[3]);
            let scale = |size| (f64::from(size) * ratio).round() as i32;
            panel.font_size = scale(panel.font_size).max(1);
            panel.prefix_size = scale(panel.prefix_size).max(1);
            panel.top_inset = panel.top_inset.map(scale);
            surface.set_font_family(settings.subtitle_styles.blocks.get(module).font_family());
            draw_sample(&mut surface, panel, module, settings, layout);
            *cache = Some(surface);
        }
        if let Some(surface) = cache {
            surface.blit(target, x, y);
        }
    }
}

fn sample_caption(text: &str, original: &str, speaker: &str) -> Caption {
    Caption {
        audio_id: String::new(),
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
                draw_broadcasts(surface, panel, &[first, second], display);
            } else {
                draw_caption(surface, panel, &first, display, module);
            }
        }
        Module::PoliceStatus => {
            let card = PoliceCard {
                title: "警情",
                lines: vec!["通报地点 · 旧码头".into(), "移动方式 · 蓝色轿车".into()],
            };
            draw_card(surface, panel, &card);
        }
        Module::Lyrics => {
            let cues = [
                sample_caption("路灯在身后亮起", "The streetlights come on", "").cue,
                sample_caption("沿着海岸走到天亮", "Follow the coast until dawn", "").cue,
                sample_caption("风还没停", "The wind keeps blowing", "").cue,
            ];
            let song = std::sync::Arc::new(crate::radio::Song {
                id: String::new(),
                title: String::new(),
                artist: String::new(),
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
            );
        }
    }
}
