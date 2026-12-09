use super::alpha::{Surface, CENTER, SINGLE, WRAP};
use crate::{
    radio::{Cue, Lyrics},
    Display,
};
use std::time::{Duration, Instant};

const SLIDE: Duration = Duration::from_millis(185);
const ACTIVE: [u8; 3] = [217, 247, 236];
const DETAIL: [u8; 3] = [216, 222, 218];
const NEIGHBOR: [u8; 3] = [169, 182, 174];

#[derive(Default)]
pub struct View {
    current: Option<Lyrics>,
    slide: Option<(Instant, f64)>,
    layout: Option<Rows>,
    lost_at: Option<Instant>,
}

impl View {
    pub fn update(&mut self, now: Instant, next: Option<Lyrics>, animate: bool) -> bool {
        if next.is_none() && self.current.is_some() {
            let lost = *self.lost_at.get_or_insert(now);
            if now - lost < Duration::from_millis(240) {
                return self.slide.is_some_and(|(start, _)| now - start < SLIDE);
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
                            && old.show_neighbors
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

    pub fn visible(&self) -> bool {
        self.current.is_some()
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
        font: i32,
        mode: Display,
        compact: bool,
        now: Instant,
    ) {
        let Some(current) = &self.current else { return };
        let [width, height] = surface.size();
        let key = ([width, height], font, mode, compact);
        if self.layout.as_ref().is_none_or(|rows| rows.key != key) {
            self.layout = Some(Rows::new(surface, key, current));
        }
        if let Some(rows) = &self.layout {
            rows.draw(surface, self.travel(now));
        }
    }
}

type LayoutKey = ([i32; 2], i32, Display, bool);

struct Rows {
    key: LayoutKey,
    edge: i32,
    title: Vec<u16>,
    title_size: i32,
    title_end: i32,
    center: i32,
    current: LyricRow,
    prev: Option<LyricRow>,
    next: Option<LyricRow>,
    active: bool,
    compact: bool,
}

impl Rows {
    fn new(surface: &mut Surface, key: LayoutKey, current: &Lyrics) -> Self {
        let ([width, height], font, mode, compact_preset) = key;
        let flow = current.show_neighbors;
        let compact = compact_preset || height < 7 * font || width < 10 * font;
        let edge = (font / 3).max(4);
        let title_size = (font * 2 / 3).max(10);
        let title = if compact_preset || compact && current.active {
            Vec::new()
        } else {
            [&current.song.title, &current.song.artist]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("  ·  ")
                .chars()
                .take(100)
                .collect::<String>()
                .encode_utf16()
                .collect()
        };
        let title_end = if title.is_empty() {
            edge
        } else {
            edge + title_size * 2
        };
        let body = (height - title_end - edge).max(1);
        let wide = (width - edge * 2).max(1);
        let main_size = if compact {
            font.min((body / 2).max(10))
        } else {
            font
        };
        let current_row = flow
            .then(|| current.song.cues.get(current.index))
            .flatten()
            .map(|cue| LyricRow::new(surface, cue, mode, wide, main_size, current.active, body))
            .unwrap_or_default();
        let neighbor = |surface: &mut Surface, index: usize| {
            current.song.cues.get(index).map(|cue| {
                LyricRow::new(
                    surface,
                    cue,
                    mode,
                    wide,
                    (font * 4 / 5).max(10),
                    false,
                    body / 4,
                )
            })
        };
        let prev = if !compact && flow {
            current
                .index
                .checked_sub(1)
                .and_then(|i| neighbor(surface, i))
        } else {
            None
        };
        let next = if !compact && flow {
            neighbor(surface, current.index + 1)
        } else {
            None
        };
        Self {
            key,
            edge,
            title,
            title_size,
            title_end,
            center: if compact {
                title_end + ((body - current_row.height) / 2).max(0)
            } else {
                title_end + body / 3
            },
            current: current_row,
            prev,
            next,
            active: current.active,
            compact,
        }
    }

    fn draw(&self, surface: &mut Surface, phase: f64) {
        let ([width, height], font, _, _) = self.key;
        let gap = (font / 3).max(4);
        let left = self.edge;
        let right = width - left;
        let stride = self.prev.as_ref().map_or(font, |row| row.height) + gap;
        let movement = if self.compact {
            0
        } else {
            (phase * f64::from(stride)).round() as i32
        };
        let top = self.center + movement;
        let area = [left, self.title_end, right, height - self.edge];
        if let Some(prev) = &self.prev {
            prev.draw(surface, area, top - stride, NEIGHBOR);
        }
        self.current.draw(
            surface,
            area,
            top,
            if self.active { ACTIVE } else { NEIGHBOR },
        );
        if let Some(next) = &self.next {
            next.draw(surface, area, top + self.current.height + gap, NEIGHBOR);
        }
        surface.text(
            &self.title,
            [left, self.edge, right, self.title_end],
            self.title_size,
            false,
            CENTER | SINGLE,
            DETAIL,
        );
    }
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
}

impl LyricRow {
    fn new(
        surface: &mut Surface,
        cue: &Cue,
        mode: Display,
        width: i32,
        size: i32,
        strong: bool,
        available: i32,
    ) -> Self {
        let translated = cue.translation.trim();
        let source = cue.source.trim();
        let primary = if (mode == Display::Source && !source.is_empty()) || translated.is_empty() {
            source
        } else {
            translated
        };
        let main = encode(primary);
        let detail = if strong
            && mode == Display::Bilingual
            && !translated.is_empty()
            && source != translated
        {
            encode(source)
        } else {
            Vec::new()
        };
        let detail_size = (size * 7 / 10).max(9);
        let max_main =
            (available.max(size) - if detail.is_empty() { 0 } else { detail_size }).max(size);
        let main_height = surface
            .measure(&main, width, size, strong, CENTER | WRAP)
            .min(max_main)
            .min(size * 4);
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
        }
    }

    fn draw(&self, surface: &mut Surface, area: [i32; 4], top: i32, color: [u8; 3]) {
        // Keep the title stationary. Rows that fully leave the viewport disappear immediately.
        if self.main.is_empty() || top < area[1] || top >= area[3] {
            return;
        }
        let [left, _, right, bottom] = area;
        let split = (top + self.main_height).min(bottom);
        surface.text(
            &self.main,
            [left, top, right, split],
            self.size,
            self.strong,
            CENTER | WRAP,
            color,
        );
        surface.text(
            &self.detail,
            [left, split, right, (top + self.height).min(bottom)],
            self.detail_size,
            false,
            CENTER | WRAP,
            DETAIL,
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
