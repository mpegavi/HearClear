use super::{
    alpha::{Surface, CENTER, LEFT, SINGLE, WRAP},
    lyrics_view, record, Display, Hud, LiveControls, Settings,
};
use crate::{
    hotkey::{KeyPress, Modifiers},
    hud_layout::{HudLayout, Module},
    radio::{Caption, Channel, PoliceCard},
    runtime_status::Report,
    LyricsPosition, PoliceDisplay, Result,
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
        Graphics::Gdi::ClientToScreen,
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct CaptionStyle {
    font: i32,
    top_inset: Option<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Panel {
    bounds: [i32; 4],
    style: CaptionStyle,
}

impl Panel {
    fn new(
        module: Module,
        [x, y, width, height]: [i32; 4],
        settings: &Settings,
        layout: Option<&HudLayout>,
    ) -> Self {
        let lyrics = matches!(module, Module::Lyrics);
        let lyrics_position = settings.subtitle_styles.lyrics_position;
        if let Some(layout) =
            layout.filter(|_| !lyrics || lyrics_position == LyricsPosition::FollowLayout)
        {
            let target = layout.place(module, width as u32, height as u32);
            let left = target.x.round() as i32;
            let top = target.y.round() as i32;
            let right = (target.x + target.width).round() as i32;
            let bottom = (target.y + target.height).round() as i32;
            let base_font = match module {
                Module::PoliceStatus => 22,
                Module::Lyrics => settings.subtitle_styles.lyrics_size.unwrap_or(27),
                _ => 27,
            };
            return Self {
                bounds: [
                    x + left,
                    y + top,
                    (right - left).max(1),
                    (bottom - top).max(1),
                ],
                style: CaptionStyle {
                    font: (f64::from(base_font) * target.scale).round().max(1.0) as i32,
                    top_inset: Some((4.0 * target.scale).round() as i32),
                },
            };
        }
        let base_font = if lyrics {
            settings
                .subtitle_styles
                .lyrics_size
                .unwrap_or(settings.text_size)
        } else {
            settings.text_size
        };
        let font = (f64::from(base_font) * f64::from(height) / 1080.0).round() as i32;
        let font = font.clamp(if lyrics { 10 } else { 16 }, 96);
        let panel_width = (width * 84 / 100).max(30);
        let panel_height = (font * 5).min(height / 2);
        let bottom = (f64::from(height) * settings.bottom_margin).round() as i32;
        let center = (width - panel_width) / 2;
        let dialogue_top = height - bottom - panel_height;
        let [left, top, panel_width] = match module {
            Module::Dialogue => [center, dialogue_top, panel_width],
            Module::Npc => [center, dialogue_top - panel_height, panel_width],
            Module::Lyrics => {
                let rail_width = width / 4;
                let bounds = if lyrics_position.compact() {
                    let edge = height * 5 / 100;
                    let compact_height = (font * 4).clamp(20, height / 3);
                    let top = if lyrics_position == LyricsPosition::Top {
                        edge
                    } else {
                        height - edge - compact_height
                    };
                    [x + width / 8, y + top, width * 3 / 4, compact_height]
                } else {
                    let left = if lyrics_position == LyricsPosition::Left {
                        width * 3 / 100
                    } else {
                        width * 72 / 100
                    };
                    [
                        x + left,
                        y + height / 5,
                        rail_width,
                        (height * 39 / 100).max(64),
                    ]
                };
                return Self {
                    bounds,
                    style: CaptionStyle {
                        font,
                        top_inset: Some(0),
                    },
                };
            }
            Module::PoliceRadio => [width * 3 / 100, height / 8, width / 3],
            Module::PoliceStatus => {
                let top = height / 8 + panel_height + 8;
                return Self {
                    bounds: [
                        x + width * 3 / 100,
                        y + top,
                        (width * 19 / 100).max(145),
                        (height - top).max(1),
                    ],
                    style: CaptionStyle {
                        font: (font * 4 / 5).clamp(13, 48),
                        top_inset: None,
                    },
                };
            }
        };
        Self {
            bounds: [x + left, y + top.max(0), panel_width, panel_height],
            style: CaptionStyle {
                font,
                top_inset: None,
            },
        }
    }
}

struct CaptionWindow {
    hwnd: HWND,
    surface: Option<Surface>,
    caption: Option<Caption>,
    card: Option<PoliceCard>,
    panel: Option<Panel>,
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
            card: None,
            panel: None,
            visible: false,
        })
    }

    fn render(
        &mut self,
        panel: Option<Panel>,
        dirty: bool,
        draw: impl FnOnce(&mut Surface, CaptionStyle),
    ) {
        let Some(panel) = panel else {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        };
        if self.panel == Some(panel) && self.visible && !dirty {
            return;
        }
        let [x, y, width, height] = panel.bounds;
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
            surface.clear();
            draw(surface, panel.style);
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
        panel: Option<Panel>,
        display: Display,
        modified: bool,
        police: bool,
    ) {
        let changed = self.caption != caption;
        let panel = panel.filter(|_| caption.is_some());
        self.render(panel, changed || modified, |surface, style| {
            if let Some(caption) = &caption {
                draw_caption(surface, style, caption, display, police);
            }
        });
        if changed {
            self.caption = caption;
        }
    }

    fn card(&mut self, card: Option<PoliceCard>, panel: Option<Panel>) {
        let changed = card != self.card;
        self.render(
            panel.filter(|_| card.is_some()),
            changed,
            |surface, style| {
                if let Some(card) = &card {
                    draw_card(surface, style.font, card);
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
        let mut settings = settings.clone();
        let settings_file = directory.join("hearclear.json");
        let mut settings_stamp = file_stamp(&settings_file);
        let mut layout = None;
        let mut layout_stamp = None;
        let mut last_layout_error = None;
        let mut last_displays = Channel::ALL.map(|channel| settings.channel_display(channel));
        let mut last_lyrics_position = settings.subtitle_styles.lyrics_position;
        let mut next_refresh = Instant::now();
        let mut allow_motion = true;
        let mut toggle_key = KeyPress::default();
        let mut setup_key = KeyPress::default();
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
            if now >= next_refresh {
                next_refresh = now + Duration::from_millis(500);
                allow_motion = motion_enabled();
                if let Some(report) = &mut report {
                    if let Ok(hud) = shared.lock() {
                        if report.channels != hud.status {
                            let previous = report.channels;
                            report.channels = hud.status;
                            if let Err(error) = report.write(directory) {
                                report.channels = previous;
                                record(
                                    log,
                                    &format!("HearClear status could not be saved: {error}"),
                                );
                            }
                        }
                    }
                }
                let stamp = file_stamp(&settings_file);
                if stamp != settings_stamp {
                    settings_stamp = stamp;
                    match Settings::read(&settings_file) {
                        Ok(next) => {
                            if next.show_subtitles != settings.show_subtitles {
                                enabled = next.show_subtitles;
                            }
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

            let mut hud = shared.lock().map(|value| value.clone()).unwrap_or_default();
            let active_bounds = foreground.filter(|_| enabled);
            if let Some(lyrics) = &hud.lyrics {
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
                    .filter(|_| settings.channels.enabled(channel))
                    .map(|bounds| Panel::new(module, bounds, &settings, layout.as_ref()));
                let index = channel as usize;
                window.caption(
                    hud.captions[index].take(),
                    panel,
                    displays[index],
                    last_displays[index] != displays[index],
                    channel == Channel::Police,
                );
            }
            let card_panel = active_bounds
                .filter(|_| {
                    settings.channels.police
                        && settings.subtitle_styles.police_display == PoliceDisplay::RadioAndCard
                })
                .map(|bounds| Panel::new(Module::PoliceStatus, bounds, &settings, layout.as_ref()));
            self.police_card.card(hud.police, card_panel);
            let lyrics_panel = active_bounds
                .filter(|_| settings.channels.music)
                .map(|bounds| Panel::new(Module::Lyrics, bounds, &settings, layout.as_ref()));
            let lyrics_position = settings.subtitle_styles.lyrics_position;
            let compact = lyrics_position.compact();
            let animate = !compact
                && lyrics_panel.is_some_and(|panel| {
                    panel.bounds[3] >= 7 * panel.style.font
                        && panel.bounds[2] >= 10 * panel.style.font
                })
                && allow_motion
                && !settings.steady_lyrics;
            let tick = self.lyrics.update(now, hud.lyrics, animate);
            let view = &mut self.lyrics;
            let index = Channel::Music as usize;
            self.lyrics_window.render(
                lyrics_panel.filter(|_| view.visible()),
                tick || last_displays[index] != displays[index]
                    || last_lyrics_position != lyrics_position,
                |surface, style| view.draw(surface, style.font, displays[index], compact, now),
            );
            last_displays = displays;
            last_lyrics_position = lyrics_position;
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
    text.trim()
        .chars()
        .take(600)
        .collect::<String>()
        .encode_utf16()
        .collect()
}

fn draw_caption(
    surface: &mut Surface,
    style: CaptionStyle,
    caption: &Caption,
    display: Display,
    police: bool,
) {
    let source = caption.cue.source.trim();
    let translation = caption.cue.translation.trim();
    let primary = if display == Display::Source && !source.is_empty() || translation.is_empty() {
        source
    } else {
        translation
    };
    let original = if display == Display::Bilingual && source != primary {
        source
    } else {
        ""
    };
    let primary = encode(primary);
    let original = encode(original);
    let [width, height] = surface.size();
    let font = style.font;
    let edge = (font / 3).max(4);
    let row_width = (width - edge * 2).max(1);
    let flags = (if police { LEFT } else { CENTER }) | WRAP;
    let smaller = (font * 3 / 4).max(9);
    let main = surface.measure(&primary, row_width, font, true, flags);
    let second = surface.measure(&original, row_width, smaller, false, flags);
    let (badge, accent) = if police {
        police_label(&caption.cue.speaker)
    } else {
        ("", AMBER)
    };
    let badge = encode(badge);
    let badge_height = if badge.is_empty() {
        0
    } else {
        smaller * 4 / 3 + edge / 2
    };
    let top = style
        .top_inset
        .unwrap_or_else(|| (height - main - second - edge - badge_height).max(edge))
        .max(3);
    surface.text(
        &badge,
        [edge, top, width - edge, top + badge_height],
        smaller,
        true,
        LEFT | SINGLE,
        accent,
    );
    let top = top + badge_height;
    let main_end = (top + main).min(height);
    surface.text(
        &primary,
        [edge, top, width - edge, main_end],
        font,
        true,
        flags,
        WHITE,
    );
    surface.text(
        &original,
        [
            edge,
            main_end,
            width - edge,
            (main_end + second).min(height),
        ],
        smaller,
        false,
        flags,
        ORIGINAL,
    );
}

fn police_label(speaker: &str) -> (&str, [u8; 3]) {
    let speaker = speaker.trim();
    let role = speaker.to_ascii_lowercase();
    if role.contains("heli") || role.contains("air") || speaker.contains("空中") {
        ("空中支援", [222, 209, 140])
    } else if role.contains("dispatch") || speaker.contains("调度") || speaker.contains("調度")
    {
        ("调度中心", AMBER)
    } else if role.contains("unit")
        || role.contains("officer")
        || role == "police_radio"
        || speaker.contains("警员")
        || speaker.contains("警員")
        || speaker.contains("警官")
    {
        ("地面警员", [241, 188, 142])
    } else if speaker.is_empty() {
        ("警用频道", AMBER)
    } else {
        (speaker, AMBER)
    }
}

fn draw_card(surface: &mut Surface, font: i32, card: &PoliceCard) {
    let [width, height] = surface.size();
    let padding = (font * 2 / 3).max(6);
    let gap = (font / 4).max(2);
    let row_width = (width - 2 * padding).max(1);
    let title_height = font * 3 / 2;
    let mut bottom = padding + title_height + gap;
    let mut rows = Vec::new();
    for line in &card.lines {
        let text = encode(line);
        let line_height = surface
            .measure(&text, row_width, font, false, LEFT | WRAP)
            .min(font * 3);
        if bottom + line_height + padding > height {
            break;
        }
        rows.push((bottom, line_height, text));
        bottom += line_height + gap;
    }
    let bottom = (bottom + padding - gap).min(height);
    surface.fill([0, 0, width, bottom], [34, 29, 24, 198]);
    surface.fill([0, 0, 2, bottom], [123, 214, 245, 235]);
    surface.text(
        &encode(card.title),
        [padding, padding, width - padding, padding + title_height],
        font,
        true,
        LEFT | SINGLE,
        AMBER,
    );
    for (top, height, line) in rows {
        surface.text(
            &line,
            [padding, top, width - padding, top + height],
            font,
            false,
            LEFT | WRAP,
            WHITE,
        );
    }
}
