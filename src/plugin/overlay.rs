use super::{
    alpha::{Glyph, InlineLine, Surface, CENTER, LEFT, MIDDLE, RIGHT, SINGLE, WRAP},
    lyrics_view, record, Display, Hud, LiveControls, Settings,
};
use crate::{
    hotkey::{KeyPress, Modifiers},
    hud_layout::{HudLayout, HudPanel, Module},
    police_status::{CardField, CardFieldKind},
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
const WHITE: [u8; 3] = Module::Dialogue.default_inks()[1];
const ORIGINAL: [u8; 3] = [208, 212, 215];
const AMBER: [u8; 3] = Module::PoliceRadio.default_inks()[0];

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
                    let edge = caption_edge(style.font_size);
                    let height = if kind == Module::PoliceRadio {
                        BroadcastRow::measure(surface, caption, display, style).height()
                    } else {
                        DialogueRows::measure(surface, caption, display, kind, style).height()
                    };
                    height + edge + style.top_inset.unwrap_or(edge).max(3)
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
                    .map(|caption| BroadcastRow::measure(surface, caption, display, style).height())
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
            panel.filter(|panel| {
                card.as_ref().is_some_and(|card| {
                    panel.paint.prefix.opacity != 0
                        || (panel.paint.body.opacity != 0 && !card.fields.is_empty())
                })
            }),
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

struct DialogueRows {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    accent: [u8; 3],
    prefix_size: i32,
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
        } else {
            "电台："
        };
        let accent = kind.default_inks()[0];
        let label = encode(label);
        let font = style.font_size;
        let width = (surface.size()[0] - 2 * caption_edge(font)).max(1);
        let prefix_size = style.prefix_size.min((width / 5).max(1));
        let first = (style.paint.prefix.opacity != 0 && !primary.is_empty()).then(|| {
            let prefix_width = surface.text_width(&label, prefix_size, false);
            let prefix_height = surface.measure(&label, width, prefix_size, false, SINGLE);
            InlineLine::measure(
                surface,
                &primary,
                width,
                font,
                false,
                [prefix_width, prefix_height],
                0,
            )
        });
        let body_height = first.as_ref().map_or_else(
            || surface.measure(&primary, width, font, false, CENTER | WRAP),
            InlineLine::height,
        );
        let original_height = surface.measure(
            &original,
            width,
            (font * 4 / 5).max(1),
            false,
            CENTER | WRAP,
        );
        Self {
            primary,
            original,
            label,
            accent,
            prefix_size,
            first,
            body_height,
            original_height,
        }
    }

    fn height(&self) -> i32 {
        self.body_height + self.original_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel) {
        let font = style.font_size;
        let edge = caption_edge(font);
        let right = surface.size()[0] - edge;
        let body_end = (top + self.body_height).min(bottom);
        let body = style.paint.body;
        if let Some(first) = &self.first {
            let [prefix, line, rest] = first.bounds([edge, top, right, body_end]);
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
                CENTER | WRAP,
                body.bgra(WHITE, 255),
            );
        } else {
            surface.text(
                &self.primary,
                [edge, top, right, body_end],
                font,
                false,
                CENTER | WRAP,
                body.bgra(WHITE, 255),
            );
        }
        surface.text(
            &self.original,
            [edge, body_end, right, bottom],
            (font * 4 / 5).max(1),
            false,
            CENTER | WRAP,
            body.bgra(ORIGINAL, 220),
        );
    }
}

fn draw_broadcasts(
    surface: &mut Surface,
    style: HudPanel,
    broadcasts: &[Caption],
    display: Display,
) {
    let height = surface.size()[1];
    let gap = caption_edge(style.font_size);
    let mut top = style.top_inset.unwrap_or(gap).max(3);
    let mut available = height - top - gap * broadcasts.len() as i32;
    let rows: Vec<_> = broadcasts
        .iter()
        .map(|caption| BroadcastRow::measure(surface, caption, display, style))
        .collect();
    let fits = rows.iter().map(BroadcastRow::height).sum::<i32>() <= available;
    for (index, row) in rows.iter().enumerate() {
        if available <= 0 {
            break;
        }
        let remaining = (rows.len() - index) as i32;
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

struct BroadcastRow {
    primary: Vec<u16>,
    original: Vec<u16>,
    badge: Vec<u16>,
    glyph: Glyph,
    accent: [u8; 3],
    padding: i32,
    flags: u32,
    prefix_size: i32,
    main_height: i32,
    original_height: i32,
    badge_height: i32,
    badge_width: i32,
    width: i32,
}

impl BroadcastRow {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
    ) -> Self {
        let (primary, original) = caption_text(caption, display);
        let (label, glyph, accent) = police_label(&caption.cue.speaker);
        let badge = encode(label);
        let font = style.font_size;
        let padding = caption_edge(font);
        let width = surface.size()[0];
        let prefix_size = style.prefix_size.min((width / 13).max(1));
        let (badge_width, badge_height) = if style.paint.prefix.opacity == 0 {
            (0, 0)
        } else {
            let reserved = surface.text_width(&encode("调度中心"), prefix_size, true)
                + prefix_size
                + 2 * padding;
            let height = surface
                .measure(&badge, width, prefix_size, true, SINGLE)
                .max(prefix_size);
            (reserved.min(width / 2), height + padding)
        };
        let badge_space = badge_width + if badge_width > 0 { padding } else { 0 };
        let desired_width = surface
            .text_width(&primary, font, true)
            .max(surface.text_width(&original, (font * 3 / 4).max(1), false));
        let width = (desired_width + badge_space + 2 * padding).min(width);
        let body_width = (width - 2 * padding - badge_space).max(1);
        let flags = (if style.align_right { RIGHT } else { LEFT }) | WRAP;
        let main_height = surface.measure(&primary, body_width, font, true, flags);
        let original_height =
            surface.measure(&original, body_width, (font * 3 / 4).max(1), false, flags);
        Self {
            primary,
            original,
            badge,
            glyph,
            accent,
            padding,
            flags,
            prefix_size,
            main_height,
            original_height,
            badge_height,
            badge_width,
            width,
        }
    }

    fn height(&self) -> i32 {
        (self.main_height + self.original_height).max(self.badge_height) + 2 * self.padding
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, latest: bool) {
        let [width, _] = surface.size();
        let frame_start = if style.align_right {
            width - self.width
        } else {
            0
        };
        let frame_end = frame_start + self.width;
        let pad = self.padding;
        let [prefix, body] = [style.paint.prefix, style.paint.body];
        surface.fill(
            [frame_start, top, frame_end, bottom],
            [25, 20, 17, body.bgra(WHITE, 124)[3]],
        );
        let frame = [110, 102, 92, body.bgra(WHITE, 115)[3]];
        surface.fill([frame_start, top, frame_end, top + 1], frame);
        surface.fill([frame_start, bottom - 1, frame_end, bottom], frame);
        let mut left = frame_start + pad;
        let mut right = frame_end - pad;
        if self.badge_width > 0 {
            let ink = prefix.bgra(self.accent, 255);
            let rail = if style.align_right {
                [frame_end - 2, top, frame_end, bottom]
            } else {
                [frame_start, top, frame_start + 2, bottom]
            };
            surface.fill(rail, prefix.bgra(self.accent, 170));
            let start = if style.align_right {
                right - self.badge_width
            } else {
                left
            };
            let end = start + self.badge_width;
            let head_height = self.badge_height.min((bottom - top).max(0));
            let head_y = top + (bottom - top - head_height) / 2;
            surface.fill(
                [start, head_y, end, head_y + head_height],
                prefix.bgra(self.accent, 38),
            );
            let size = self.prefix_size.min(head_height);
            surface.icon(
                self.glyph,
                [start + pad / 2, head_y + (head_height - size) / 2],
                size,
                ink,
            );
            surface.text(
                &self.badge,
                [
                    start + size + pad,
                    head_y,
                    end - pad / 2,
                    head_y + head_height,
                ],
                self.prefix_size,
                true,
                LEFT | SINGLE | MIDDLE,
                ink,
            );
            if style.align_right {
                right = start - pad;
            } else {
                left = end + pad;
            }
        }
        let content_bottom = bottom - pad;
        let line_top = top
            + pad
            + ((bottom - top - 2 * pad - self.main_height - self.original_height) / 2).max(0);
        let split = (line_top + self.main_height).min(content_bottom);
        surface.text(
            &self.primary,
            [left, line_top, right, split],
            style.font_size,
            true,
            self.flags,
            body.bgra(
                if latest { WHITE } else { ORIGINAL },
                if latest { 255 } else { 215 },
            ),
        );
        surface.text(
            &self.original,
            [left, split, right, content_bottom],
            (style.font_size * 3 / 4).max(1),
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

fn card_field_style(kind: CardFieldKind) -> (&'static str, Glyph, [u8; 3]) {
    match kind {
        CardFieldKind::Event => ("警讯", Glyph::Shield, [130, 153, 248]),
        CardFieldKind::Mobility => ("移动", Glyph::Car, [162, 228, 156]),
        CardFieldKind::Location => ("位置", Glyph::Pin, [237, 204, 154]),
        CardFieldKind::Appearance => ("外观", Glyph::Person, [228, 198, 183]),
        CardFieldKind::Support => ("支援", Glyph::Air, AMBER),
    }
}

struct CardLayout {
    values: Vec<(Vec<u16>, i32)>,
    padding: i32,
    gap: i32,
    icon_size: i32,
    label_size: i32,
    label_width: i32,
    header_height: i32,
}

impl CardLayout {
    fn measure(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> Self {
        let width = surface.size()[0];
        let font = style.font_size;
        let padding = (font * 2 / 3).max(6);
        let gap = (font / 4).max(2);
        let icon_size = (font * 4 / 5).max(1).min((width / 10).max(1));
        let label_size = (font * 3 / 4).max(1).min((width / 8).max(1));
        let label_width =
            icon_size + gap * 2 + surface.text_width(&encode("位置"), label_size, true);
        let value_width = (width - 2 * padding - label_width).max(1);
        let header_height = if style.paint.prefix.opacity == 0 {
            0
        } else {
            let size = style.prefix_size.min((width / 5).max(1));
            let height = surface.measure(
                &encode(&card.heading),
                (width - 2 * padding - size - gap).max(1),
                size,
                true,
                LEFT | WRAP,
            );
            height.max(size) + 2 * gap
        };
        let values = card
            .fields
            .iter()
            .map(|field| {
                let value = encode(&field.value);
                let height = surface
                    .measure(&value, value_width, font, true, LEFT | WRAP)
                    .max(icon_size);
                (value, height)
            })
            .collect();
        Self {
            values,
            padding,
            gap,
            icon_size,
            label_size,
            label_width,
            header_height,
        }
    }

    fn height(&self) -> i32 {
        2 * self.padding
            + self.header_height
            + self
                .values
                .iter()
                .map(|(_, height)| height + self.gap)
                .sum::<i32>()
    }
}

fn card_height(surface: &mut Surface, style: HudPanel, card: &PoliceCard) -> i32 {
    CardLayout::measure(surface, style, card).height()
}

fn draw_card(surface: &mut Surface, style: HudPanel, card: &PoliceCard) {
    let [width, height] = surface.size();
    let layout = CardLayout::measure(surface, style, card);
    let padding = layout.padding;
    let gap = layout.gap;
    let bottom = layout.height().min(height);
    let prefix = style.paint.prefix.bgra(AMBER, 255);
    let body = style.paint.body.bgra(WHITE, 255);
    let background_alpha =
        style.paint.prefix.bgra(AMBER, 200)[3].max(style.paint.body.bgra(WHITE, 200)[3]);
    surface.fill([0, 0, width, bottom], [36, 29, 21, background_alpha]);
    let frame = [94, 85, 69, background_alpha];
    surface.fill([0, 0, width, 1], frame);
    surface.fill([0, bottom - 1, width, bottom], frame);
    let right = width - padding;
    let mut top = padding;
    if layout.header_height > 0 {
        let size = style
            .prefix_size
            .min((width / 5).max(1))
            .min((bottom - top).max(0));
        let end = (top + layout.header_height).min(bottom);
        surface.icon(Glyph::Shield, [padding, top], size, prefix);
        surface.text(
            &encode(&card.heading),
            [padding + size + gap, top, right, end],
            size,
            true,
            LEFT | WRAP,
            prefix,
        );
        if !card.fields.is_empty() {
            surface.fill(
                [padding, end - 1, right, end],
                [112, 104, 94, prefix[3] / 2],
            );
            top = end + gap;
        }
    }
    for (field, (value, line_height)) in card.fields.iter().zip(layout.values) {
        let end = (top + line_height).min(bottom - padding);
        if end <= top {
            break;
        }
        let (label, glyph, accent) = card_field_style(field.kind);
        let icon_ink = style.paint.body.bgra(accent, 240);
        let label_ink = style.paint.body.bgra(ORIGINAL, 220);
        if field.kind == CardFieldKind::Support {
            surface.fill(
                [padding, top, right, end],
                style.paint.body.bgra(accent, 34),
            );
        }
        surface.icon(
            glyph,
            [padding, top],
            layout.icon_size.min(end - top),
            icon_ink,
        );
        surface.text(
            &encode(label),
            [
                padding + layout.icon_size + gap,
                top,
                padding + layout.label_width - gap,
                end,
            ],
            layout.label_size,
            true,
            LEFT | SINGLE,
            label_ink,
        );
        surface.text(
            &value,
            [padding + layout.label_width, top, right, end],
            style.font_size,
            true,
            LEFT | WRAP,
            body,
        );
        top = end + gap;
    }
}

/// Renders the layout editor's sample content with the same painter as the HUD.
#[derive(Default)]
pub struct PreviewPainter {
    panels: [Option<PreviewFrame>; Module::ALL.len()],
}

struct PreviewFrame {
    surface: Surface,
    align_right: bool,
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
            frame.surface.size() != [width, height] || frame.align_right != panel.align_right
        }) {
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
            *cache = Some(PreviewFrame {
                surface,
                align_right: panel.align_right,
            });
        }
        if let Some(frame) = cache {
            frame.surface.blit(target, x, y);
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
                heading: "失去目视".into(),
                fields: vec![
                    CardField {
                        kind: CardFieldKind::Mobility,
                        value: "蓝色轿车".into(),
                    },
                    CardField {
                        kind: CardFieldKind::Location,
                        value: "旧码头".into(),
                    },
                    CardField {
                        kind: CardFieldKind::Support,
                        value: "空中一号 · 在途".into(),
                    },
                ],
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
