use super::{
    alpha::{InlineLine, Surface, CENTER, LEFT, MIDDLE, SINGLE, WRAP},
    reading_time,
};
use crate::{
    hud_layout::{HudPanel, Module},
    radio::{Cue, Lyrics},
    Display, LyricsMode,
};
use std::time::{Duration, Instant};

const SLIDE: Duration = Duration::from_millis(185);
const SCROLL_HOLD: Duration = Duration::from_millis(950);
const ACTIVE: [u8; 3] = Module::Lyrics.default_inks()[1];
const DETAIL: [u8; 3] = [216, 222, 218];
const NEIGHBOR: [u8; 3] = [169, 182, 174];

#[derive(Default)]
pub struct View {
    current: Option<Lyrics>,
    slide: Option<(Instant, f64)>,
    layout: Option<Rows>,
    lost_at: Option<Instant>,
    read_until: Option<Instant>,
}

impl View {
    pub fn update(
        &mut self,
        now: Instant,
        next: Option<Lyrics>,
        mode: LyricsMode,
        animate: bool,
    ) -> bool {
        if mode == LyricsMode::SingleLine {
            if let Some(line) = next.as_ref().filter(|line| line.active) {
                let same = self.current.as_ref().is_some_and(|current| {
                    current.song.id == line.song.id && current.index == line.index && current.active
                });
                if !same || self.read_until.is_none() {
                    self.read_until = line.song.cues.get(line.index).map(|cue| {
                        now + reading_time(cue).min(Duration::from_secs(4))
                    });
                }
                let tail = now + Duration::from_millis(350);
                self.read_until = Some(self.read_until.unwrap_or(tail).max(tail));
            } else if self.read_until.is_some_and(|end| now < end)
                && self.current.as_ref().is_some_and(|current| {
                    current.active && next.as_ref().is_none_or(|line| line.song.id == current.song.id)
                })
            {
                return self.slide.take().is_some();
            } else {
                self.read_until = None;
            }
        } else {
            self.read_until = None;
        }
        if mode == LyricsMode::Scroll && next.is_none() && self.current.is_some() {
            let lost = *self.lost_at.get_or_insert(now);
            if now - lost < SCROLL_HOLD {
                if !animate || self.slide.is_some_and(|(start, _)| now - start >= SLIDE) {
                    return self.slide.take().is_some();
                }
                return self.slide.is_some();
            }
        } else {
            self.lost_at = None;
        }
        let unchanged = match (&self.current, &next) {
            (Some(old), Some(new)) => {
                old.song.id == new.song.id
                    && old.index == new.index
                    && old.active == new.active
                    && old.show_neighbors == new.show_neighbors
            }
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            let can_slide = animate
                && self
                    .current
                    .as_ref()
                    .zip(next.as_ref())
                    .is_some_and(|(old, new)| {
                        old.song.id == new.song.id
                            && old.index.checked_add(1) == Some(new.index)
                            && new.active
                    });
            self.slide = can_slide.then(|| (now, (1.0 + self.travel(now)).min(1.4)));
            self.current = next;
            self.layout = None;
            return true;
        }
        if !animate && self.slide.take().is_some() {
            return true;
        }
        if self.slide.is_some_and(|(start, _)| now - start >= SLIDE) {
            self.slide = None;
            return true;
        }
        self.slide.is_some()
    }

    pub fn visible(&self, mode: LyricsMode) -> bool {
        self.current.as_ref().is_some_and(|current| {
            mode == LyricsMode::Scroll || current.active
        })
    }

    fn travel(&self, now: Instant) -> f64 {
        self.slide.map_or(0.0, |(start, from)| {
            let progress =
                (now.saturating_duration_since(start).as_secs_f64() / SLIDE.as_secs_f64()).min(1.0);
            from * (1.0 - progress).powi(3)
        })
    }

    pub fn draw(
        &mut self,
        surface: &mut Surface,
        style: HudPanel,
        mode: Display,
        lyrics_mode: LyricsMode,
        now: Instant,
    ) {
        let Some(current) = &self.current else { return };
        if lyrics_mode == LyricsMode::SingleLine {
            if let Some(cue) = current.song.cues.get(current.index) {
                draw_single_line(surface, cue, style, mode);
            }
            return;
        }
        let [width, height] = surface.size();
        let key = (
            [width, height],
            style.font_size,
            mode,
            note_size(style, width, height),
        );
        if self
            .layout
            .as_ref()
            .is_none_or(|rows| rows.key != key || rows.font_family != surface.font_family())
        {
            self.layout = Some(Rows::new(surface, key, current));
        }
        if let Some(rows) = &self.layout {
            rows.draw(surface, self.travel(now), style);
        }
    }
}

type LayoutKey = ([i32; 2], i32, Display, i32);

struct Rows {
    key: LayoutKey,
    font_family: String,
    edge: i32,
    center: i32,
    current: LyricRow,
    prev: Option<LyricRow>,
    next: Option<LyricRow>,
    active: bool,
}

impl Rows {
    fn new(surface: &mut Surface, key: LayoutKey, current: &Lyrics) -> Self {
        let ([width, height], font, mode, icon) = key;
        let edge = (font / 3).max(4);
        let wide = (width - edge * 2).max(1);
        let compact = height < 7 * font || wide < 8 * font;
        let body = (height - 2 * edge).max(1);
        let main_size = if compact {
            font.min((body / 2).max(10))
        } else {
            font
        };
        let current_row = current
            .song
            .cues
            .get(current.index)
            .map(|cue| {
                LyricRow::new(
                    surface,
                    cue,
                    mode,
                    [wide, body],
                    main_size,
                    current.active,
                    icon,
                )
            })
            .unwrap_or_default();
        let neighbor = |surface: &mut Surface, index: usize| {
            current.song.cues.get(index).map(|cue| {
                LyricRow::new(
                    surface,
                    cue,
                    mode,
                    [wide, body / 4],
                    (font * 4 / 5).max(10),
                    false,
                    0,
                )
            })
        };
        let prev = if !compact {
            current
                .index
                .checked_sub(1)
                .and_then(|i| neighbor(surface, i))
        } else {
            None
        };
        let next = if !compact {
            neighbor(surface, current.index + 1)
        } else {
            None
        };
        Self {
            key,
            font_family: surface.font_family().into(),
            edge,
            center: edge + ((body - current_row.height) / 2).max(0),
            current: current_row,
            prev,
            next,
            active: current.active,
        }
    }

    fn draw(&self, surface: &mut Surface, phase: f64, style: HudPanel) {
        let ([width, height], font, _, _) = self.key;
        let gap = (font / 3).max(4);
        let left = self.edge;
        let right = width - self.edge;
        let stride = self.prev.as_ref().map_or(font, |row| row.height) + gap;
        let area = [left, self.edge, right, height - self.edge];
        let motion = (phase * f64::from(stride)).round() as i32;
        let last_top = (area[3] - self.current.height).max(self.edge);
        let top = (self.center + motion).min(last_top);
        if let Some(prev) = &self.prev {
            prev.draw(surface, area, top - stride, style, false);
        }
        self.current.draw(surface, area, top, style, self.active);
        if let Some(next) = &self.next {
            next.draw(surface, area, top + self.current.height + gap, style, false);
        }
    }
}

fn note_size(style: HudPanel, width: i32, height: i32) -> i32 {
    if style.paint.prefix.opacity == 0 {
        0
    } else {
        style.prefix_size.min(width / 3).min(height)
    }
}

fn draw_single_line(surface: &mut Surface, cue: &Cue, style: HudPanel, mode: Display) {
    let font = style.font_size;
    let (primary, original) = lyric_text(cue, mode);
    let mut text = if original.is_empty() {
        encode(primary)
    } else {
        encode(&format!("{primary}  /  {original}"))
    };
    for unit in &mut text {
        if matches!(*unit, 10 | 13) {
            *unit = 32;
        }
    }
    let [width, height] = surface.size();
    let edge = (font / 3).max(4);
    let icon = note_size(style, width, height);
    let note_width = surface.music_note_width(icon);
    let gap = if icon > 0 { (font / 12).max(1) } else { 0 };
    let available = (width - edge * 2 - note_width - gap).max(0);
    let text_width = surface.text_width(&text, font, true).min(available);
    let left = edge + ((width - edge * 2 - note_width - gap - text_width) / 2).max(0);
    surface.music_note(
        [left, 0, left + note_width, height],
        icon,
        style.paint.prefix.bgra(ACTIVE, 255),
    );
    surface.text(
        &text,
        [
            left + note_width + gap,
            0,
            (left + note_width + gap + text_width).min(width - edge),
            height,
        ],
        font,
        true,
        LEFT | SINGLE | MIDDLE,
        style.paint.body.bgra(ACTIVE, 255),
    );
}

fn lyric_text(cue: &Cue, mode: Display) -> (&str, &str) {
    let source = cue.source.trim();
    let translated = cue.translation.trim();
    let primary = if (mode == Display::Source && !source.is_empty()) || translated.is_empty() {
        source
    } else {
        translated
    };
    let original = if mode == Display::Bilingual && source != primary { source } else { "" };
    (primary, original)
}

#[derive(Default)]
struct LyricRow {
    main: Vec<u16>,
    detail: Vec<u16>,
    size: i32,
    detail_size: i32,
    main_height: i32,
    height: i32,
    strong: bool,
    note: Option<InlineLine>,
    note_size: i32,
}

impl LyricRow {
    fn new(
        surface: &mut Surface,
        cue: &Cue,
        mode: Display,
        [width, available]: [i32; 2],
        size: i32,
        strong: bool,
        note_size: i32,
    ) -> Self {
        let (primary, original) = lyric_text(cue, mode);
        let main = encode(primary);
        let detail = if strong { encode(original) } else { Vec::new() };
        let detail_size = (size * 7 / 10).max(9);
        let note = if note_size > 0 && !main.is_empty() {
            let width_note = surface.music_note_width(note_size);
            Some(InlineLine::measure(
                surface,
                &main,
                width,
                size,
                strong,
                [width_note, note_size],
                (size / 12).max(1),
            ))
        } else {
            None
        };
        let max_main = (available.max(size) - if detail.is_empty() { 0 } else { detail_size })
            .max(size.min(available.max(1)));
        let main_height = note
            .as_ref()
            .map_or_else(
                || surface.measure(&main, width, size, strong, CENTER | WRAP),
                InlineLine::height,
            )
            .min(max_main)
            .min((size * 4).max(note_size));
        let detail_height = surface
            .measure(&detail, width, detail_size, false, CENTER | WRAP)
            .min((available - main_height).max(0))
            .min(detail_size * 3);
        Self {
            main,
            detail,
            size,
            detail_size,
            main_height,
            height: main_height + detail_height,
            strong,
            note,
            note_size,
        }
    }

    fn draw(&self, surface: &mut Surface, area: [i32; 4], top: i32, style: HudPanel, active: bool) {
        if self.main.is_empty() || top < area[1] || top >= area[3] {
            return;
        }
        let [left, _, right, bottom] = area;
        let split = (top + self.main_height).min(bottom);
        let ink = style.paint.body;
        let color = ink.bgra(
            if active { ACTIVE } else { NEIGHBOR },
            if active { 255 } else { 170 },
        );
        if let Some(note) = &self.note {
            let [prefix, line, rest] = note.bounds([left, top, right, split]);
            surface.music_note(prefix, self.note_size, style.paint.prefix.bgra(ACTIVE, 255));
            surface.text(
                &self.main[..note.first_end],
                line,
                self.size,
                self.strong,
                LEFT | SINGLE | MIDDLE,
                color,
            );
            surface.text(
                &self.main[note.rest_start..],
                rest,
                self.size,
                self.strong,
                CENTER | WRAP,
                color,
            );
        } else {
            surface.text(
                &self.main,
                [left, top, right, split],
                self.size,
                self.strong,
                CENTER | WRAP,
                color,
            );
        }
        surface.text(
            &self.detail,
            [left, split, right, (top + self.height).min(bottom)],
            self.detail_size,
            false,
            CENTER | WRAP,
            ink.bgra(DETAIL, 205),
        );
    }
}

fn encode(text: &str) -> Vec<u16> {
    let mut line = String::new();
    let mut previous = ' ';
    for ch in text.chars().take(320) {
        if matches!(ch, '(' | '（') && !line.trim().is_empty() && previous != '\n' {
            while line.ends_with(' ') {
                line.pop();
            }
            line.push('\n');
        }
        line.push(ch);
        previous = ch;
    }
    line.encode_utf16().collect()
}
