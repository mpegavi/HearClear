use super::alpha::{InlineLine, Surface, CENTER, LEFT, MIDDLE, SINGLE, WRAP};
use crate::{
    caption_timing::reading_time,
    hud_layout::{HudPanel, Module},
    radio::{Cue, Lyrics},
    Display, LyricsMode,
};
use std::time::{Duration, Instant};

const SLIDE: Duration = Duration::from_millis(185);
const SCROLL_HOLD: Duration = Duration::from_millis(1400);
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
                    self.read_until = line
                        .song
                        .cues
                        .get(line.index)
                        .map(|cue| now + reading_time(cue).min(Duration::from_secs(4)));
                }
                let tail = now + Duration::from_millis(350);
                self.read_until = Some(self.read_until.unwrap_or(tail).max(tail));
            } else if self.read_until.is_some_and(|end| now < end)
                && self.current.as_ref().is_some_and(|current| {
                    current.active
                        && next
                            .as_ref()
                            .is_none_or(|line| line.song.id == current.song.id)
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
        let progress_changed = match (&mut self.current, next) {
            (Some(current), Some(next)) if current.progress != next.progress => {
                current.progress = next.progress;
                animate && mode == LyricsMode::Scroll
            }
            _ => false,
        };
        if !animate && self.slide.take().is_some() {
            return true;
        }
        if self.slide.is_some_and(|(start, _)| now - start >= SLIDE) {
            self.slide = None;
            return true;
        }
        self.slide.is_some() || progress_changed
    }

    pub fn visible(&self, mode: LyricsMode) -> bool {
        self.current.as_ref().is_some_and(|current| {
            if mode == LyricsMode::Scroll {
                current.show_neighbors
                    || !current.song.title.is_empty()
                    || !current.song.artist.is_empty()
            } else {
                current.active
            }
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
        animate: bool,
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
            style.letter_spacing,
        );
        if self
            .layout
            .as_ref()
            .is_none_or(|rows| rows.key != key || rows.font_family != surface.font_family())
        {
            self.layout = Some(Rows::new(surface, key, current));
        }
        if let Some(rows) = &self.layout {
            let progress = if animate { current.progress } else { None };
            rows.draw(surface, self.travel(now), style, progress);
        }
    }
}

type LayoutKey = ([i32; 2], i32, Display, i32, i32);

struct Rows {
    key: LayoutKey,
    font_family: String,
    edge: i32,
    center: i32,
    current: LyricRow,
    prev: Option<LyricRow>,
    next: Option<LyricRow>,
    active: bool,
    show_lines: bool,
    metadata: SongMetadata,
}

#[derive(Default)]
struct SongMetadata {
    title: Vec<u16>,
    artist: Vec<u16>,
    title_size: i32,
    artist_size: i32,
    title_height: i32,
    artist_height: i32,
}

impl SongMetadata {
    fn new(surface: &mut Surface, current: &Lyrics, width: i32, font: i32) -> Self {
        let encode = |text: &str| text.trim().encode_utf16().take(160).collect::<Vec<_>>();
        let title = encode(&current.song.title);
        let artist = encode(&current.song.artist);
        let title_size = (font * 3 / 4).max(9);
        let artist_size = (font * 3 / 5).max(8);
        let title_height = surface
            .measure(&title, width, title_size, true, CENTER | WRAP)
            .min(title_size * 3);
        let artist_height = surface.measure(&artist, width, artist_size, false, CENTER | SINGLE);
        Self {
            title,
            artist,
            title_size,
            artist_size,
            title_height,
            artist_height,
        }
    }

    fn height(&self) -> i32 {
        self.title_height + self.artist_height
    }

    fn draw(&self, surface: &mut Surface, area: [i32; 4], style: HudPanel) {
        let [left, top, right, bottom] = area;
        let middle = (top + self.title_height).min(bottom);
        let end = (middle + self.artist_height).min(bottom);
        surface.text(
            &self.title,
            [left, top, right, middle],
            self.title_size,
            true,
            CENTER | WRAP,
            style.paint.body.bgra(ACTIVE, 235),
        );
        surface.text(
            &self.artist,
            [left, middle, right, end],
            self.artist_size,
            false,
            CENTER | SINGLE,
            style.paint.body.bgra(DETAIL, 204),
        );
    }
}

impl Rows {
    fn new(surface: &mut Surface, key: LayoutKey, current: &Lyrics) -> Self {
        let ([width, height], font, mode, icon, _) = key;
        let edge = (font / 3).max(4);
        let wide = (width - edge * 2).max(1);
        let compact = height < 7 * font || wide < 8 * font;
        let metadata = if !compact || !current.show_neighbors {
            SongMetadata::new(surface, current, wide, font)
        } else {
            SongMetadata::default()
        };
        let header = metadata.height() + if metadata.height() > 0 { edge } else { 0 };
        let body = (height - 2 * edge - header).max(1);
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
            center: edge + header + ((body - current_row.height) / 2).max(0),
            current: current_row,
            prev,
            next,
            active: current.active,
            show_lines: current.show_neighbors,
            metadata,
        }
    }

    fn draw(&self, surface: &mut Surface, phase: f64, style: HudPanel, progress: Option<u8>) {
        let ([width, height], font, _, _, _) = self.key;
        let gap = (font / 3).max(4);
        let left = self.edge;
        let right = width - self.edge;
        let stride = self.prev.as_ref().map_or(font, |row| row.height) + gap;
        self.metadata
            .draw(surface, [left, self.edge, right, height - self.edge], style);
        if !self.show_lines {
            return;
        }
        let header = if self.metadata.height() > 0 {
            self.metadata.height() + self.edge
        } else {
            0
        };
        let area = [left, self.edge + header, right, height - self.edge];
        let motion = (phase * f64::from(stride)).round() as i32;
        let last_top = (area[3] - self.current.height).max(self.edge);
        let top = (self.center + motion).min(last_top);
        if let Some(prev) = &self.prev {
            prev.draw(surface, area, top - stride, style, false, None);
        }
        self.current
            .draw(surface, area, top, style, self.active, progress);
        if let Some(next) = &self.next {
            next.draw(
                surface,
                area,
                top + self.current.height + gap,
                style,
                false,
                None,
            );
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
    let flatten = |text: &str| {
        text.encode_utf16()
            .map(|unit| if matches!(unit, 10 | 13) { 32 } else { unit })
            .collect::<Vec<_>>()
    };
    let primary = flatten(&primary);
    let original = flatten(&original);
    let [width, height] = surface.size();
    let edge = (font / 3).max(4);
    let icon = note_size(style, width, height);
    let note_width = surface.music_note_width(icon);
    let gap = if icon > 0 { (font / 12).max(1) } else { 0 };
    let available = (width - edge * 2 - note_width - gap).max(0);
    let text_width = surface.text_width(&primary, font, true).min(available);
    let original_size = (font * 4 / 5).max(8).min(font);
    let detail_gap = (font / 3).max(4);
    let detail_budget = available - text_width - detail_gap;
    let detail_width = if !original.is_empty() && detail_budget >= original_size * 2 {
        surface
            .with_original(|surface| surface.text_width(&original, original_size, false))
            .min(detail_budget)
    } else {
        0
    };
    let detail_total = if detail_width > 0 {
        detail_gap + detail_width
    } else {
        0
    };
    let left = edge + ((available - text_width - detail_total) / 2).max(0);
    surface.music_note(
        [left, 0, left + note_width, height],
        icon,
        style.paint.prefix.bgra(ACTIVE, 255),
    );
    surface.text(
        &primary,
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
    if detail_width > 0 {
        let start = left + note_width + gap + text_width + detail_gap;
        surface.with_original(|surface| {
            surface.text(
                &original,
                [start, 0, start + detail_width, height],
                original_size,
                false,
                LEFT | SINGLE | MIDDLE,
                style.paint.body.bgra(DETAIL, 205),
            );
        });
    }
}

fn lyric_text(cue: &Cue, mode: Display) -> (String, String) {
    let source = display_lyric(cue.source.trim());
    let translated = display_lyric(cue.translation.trim());
    let primary = if (mode == Display::Source && !source.is_empty()) || translated.is_empty() {
        source.clone()
    } else {
        translated
    };
    let original = if mode == Display::Bilingual && source != primary {
        source
    } else {
        String::new()
    };
    (primary, original)
}

/// Drop periods that only close a lyric line. Stored cue text and timing stay unchanged.
fn display_lyric(text: &str) -> String {
    text.lines()
        .map(|line| {
            let closers = [
                ' ', '\t', '.', '。', '．', '"', '\'', '”', '’', '」', '』', '）', ')', ']', '】',
                '》', '〉', '}', '»',
            ];
            let chars: Vec<char> = line.chars().collect();
            let mut index = chars.len();
            while index > 0 && closers.contains(&chars[index - 1]) {
                index -= 1;
            }
            if chars[index..].iter().any(|c| matches!(c, '.' | '。' | '．')) {
                let mut kept = chars[..index].to_vec();
                kept.extend(chars[index..].iter().copied().filter(|c| !matches!(c, '.' | '。' | '．')));
                kept.into_iter().collect()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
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
        let main = encode(&primary);
        let detail = if strong { encode(&original) } else { Vec::new() };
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
            .with_original(|surface| {
                surface.measure(&detail, width, detail_size, false, CENTER | WRAP)
            })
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

    fn draw(
        &self,
        surface: &mut Surface,
        area: [i32; 4],
        top: i32,
        style: HudPanel,
        active: bool,
        progress: Option<u8>,
    ) {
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
            let (first_progress, rest_progress) = progress.map_or((None, None), |percent| {
                let first = note.first_end.max(1);
                let later = self.main.len().saturating_sub(note.rest_start);
                let covered = usize::from(percent) * (first + later);
                let a = (covered / first).min(100) as u8;
                let b = (covered.saturating_sub(first * 100) / later.max(1)).min(100) as u8;
                (Some(a), Some(b))
            });
            surface.music_note(prefix, self.note_size, style.paint.prefix.bgra(ACTIVE, 255));
            surface.lyric_text(
                &self.main[..note.first_end],
                line,
                self.size,
                self.strong,
                LEFT | SINGLE | MIDDLE,
                color,
                first_progress,
            );
            surface.lyric_text(
                &self.main[note.rest_start..],
                rest,
                self.size,
                self.strong,
                CENTER | WRAP,
                color,
                rest_progress,
            );
        } else {
            surface.lyric_text(
                &self.main,
                [left, top, right, split],
                self.size,
                self.strong,
                CENTER | WRAP,
                color,
                progress,
            );
        }
        surface.with_original(|surface| {
            surface.text(
                &self.detail,
                [left, split, right, (top + self.height).min(bottom)],
                self.detail_size,
                false,
                CENTER | WRAP,
                ink.bgra(DETAIL, 205),
            );
        });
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
