use super::alpha::{InlineLine, Surface, CENTER, LEFT, MIDDLE, SINGLE, WRAP};
use crate::{
    caption_timing::reading_time,
    hud_layout::{HudPanel, Module},
    lyric_layout,
    radio::{Cue, Lyrics},
    Display, LyricsMode,
};
use std::time::{Duration, Instant};

const SLIDE: Duration = Duration::from_millis(210);
const SCROLL_HOLD: Duration = Duration::from_millis(1400);
const ACTIVE: [u8; 3] = Module::Lyrics.default_inks()[1];
const DETAIL: [u8; 3] = [216, 222, 218];
const NEIGHBOR: [u8; 3] = [169, 182, 174];

/// 已解析好的换句滑动：三槽位（上一句、当前句、下一句）的起点偏移。
struct Slide {
    start: Instant,
    offsets: [i32; 3],
}

/// 刚发生换句、还没拿到新布局三槽位静止位置时的滑动快照。
struct PendingSlide {
    start: Instant,
    /// 切换瞬间旧布局三槽位真正画在屏上的（曲句下标，顶边）。
    old: Option<[Option<(usize, i32)>; 3]>,
    /// +1 往后翻（歌词向上走），-1 往前翻。
    direction: i32,
    /// 没有可匹配旧行时的整叠起始位移；0 表示按新布局当前行行高推。
    fallback: i32,
}

#[derive(Default)]
pub struct View {
    current: Option<Lyrics>,
    slide: Option<Slide>,
    pending: Option<PendingSlide>,
    layout: Option<Rows>,
    lost_at: Option<Instant>,
    read_until: Option<Instant>,
    /// 本帧只有逐字进度变了（没有换行、没有滑入）：可以只重画当前行。
    partial: bool,
}

impl View {
    pub fn update(
        &mut self,
        now: Instant,
        next: Option<Lyrics>,
        mode: LyricsMode,
        animate: bool,
    ) -> bool {
        // 默认整帧重画：只有「纯逐字进度变化」这一种情况才走局部重画。
        self.partial = false;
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
                return self.slide.take().is_some() || self.pending.take().is_some();
            } else {
                self.read_until = None;
            }
        } else {
            self.read_until = None;
        }
        if mode == LyricsMode::Scroll && next.is_none() && self.current.is_some() {
            let lost = *self.lost_at.get_or_insert(now);
            if now - lost < SCROLL_HOLD {
                if !animate
                    || self
                        .slide
                        .as_ref()
                        .is_some_and(|slide| now - slide.start >= SLIDE)
                {
                    return self.slide.take().is_some() || self.pending.take().is_some();
                }
                return self.slide.is_some() || self.pending.is_some();
            }
        } else {
            self.lost_at = None;
        }
        let unchanged = match (&self.current, &next) {
            (Some(old), Some(new)) => {
                old.song.id == new.song.id
                    && old.index == new.index
                    && old.prev == new.prev
                    && old.next == new.next
                    && old.active == new.active
                    && old.show_neighbors == new.show_neighbors
            }
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            let slide = animate && mode == LyricsMode::Scroll && next.is_some();
            let same_song = self
                .current
                .as_ref()
                .zip(next.as_ref())
                .is_some_and(|(old, new)| old.song.id == new.song.id);
            let direction = match (&self.current, &next) {
                (Some(old), Some(new)) if same_song && new.index < old.index => -1,
                _ => 1,
            };
            // 同歌时记录旧布局三条槽位真正画在屏上的位置（含正在进行的滑动相位），
            // 让新画面从旧位置出发；换歌或首次出现则没有可对齐的旧行。
            let old = if slide && same_song {
                let phase = self.phase(now);
                let offsets = self.slide.as_ref().map_or([0; 3], |slide| slide.offsets);
                self.layout.as_ref().map(|rows| {
                    let rest = rows.rest_tops();
                    [
                        rest[0].map(|(index, top)| {
                            (index, top + lyric_layout::slide_shift(offsets[0], phase))
                        }),
                        rest[1].map(|(index, top)| {
                            (index, top + lyric_layout::slide_shift(offsets[1], phase))
                        }),
                        rest[2].map(|(index, top)| {
                            (index, top + lyric_layout::slide_shift(offsets[2], phase))
                        }),
                    ]
                })
            } else {
                None
            };
            let fallback = self.layout.as_ref().map_or(0, Rows::row_step);
            self.pending = slide.then_some(PendingSlide {
                start: now,
                old,
                direction,
                fallback,
            });
            self.slide = None;
            self.current = next;
            self.layout = None;
            return true;
        }
        let progress_changed = match (&mut self.current, next) {
            (Some(current), Some(next)) if current.progress != next.progress => {
                current.progress = next.progress;
                // 单行模式同样按进度重画（逐字高亮）；关掉动态效果时只记住进度不重画。
                animate
            }
            _ => false,
        };
        // 只有逐字进度变了、又没有滑入动画时，行位置是稳的：
        // 这时 Scroll 只重画当前行（静态行零成本）；单行模式没有持久行带，走整帧重画。
        self.partial = mode == LyricsMode::Scroll
            && progress_changed
            && self.slide.is_none()
            && self.pending.is_none();
        if !animate && (self.slide.take().is_some() || self.pending.take().is_some()) {
            return true;
        }
        if self
            .slide
            .as_ref()
            .is_some_and(|slide| now - slide.start >= SLIDE)
        {
            self.slide = None;
            return true;
        }
        self.slide.is_some() || self.pending.is_some() || progress_changed
    }

    /// 是否还有时间驱动的动画在跑（切行滑入）。
    pub fn animating(&self) -> bool {
        self.slide.is_some() || self.pending.is_some()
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

    /// 当前滑动的剩余相位：1 = 起点，0 = 静止。
    fn phase(&self, now: Instant) -> f64 {
        self.slide.as_ref().map_or(0.0, |slide| {
            lyric_layout::slide_phase(
                now.saturating_duration_since(slide.start).as_secs_f64(),
                SLIDE.as_secs_f64(),
            )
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
        let partial = self.partial;
        self.partial = false;
        let Some(current) = &self.current else { return };
        if lyrics_mode == LyricsMode::SingleLine {
            // 单行画进的是同一个持久位图：丢掉 Scroll 布局缓存，切回多行时
            // 必须整帧重建，不能拿旧布局做局部行带重画。
            self.layout = None;
            self.slide = None;
            self.pending = None;
            if let Some(cue) = current.song.cues.get(current.index) {
                let progress = if animate { current.progress } else { None };
                draw_single_line(surface, cue, style, mode, progress);
            }
            return;
        }
        let [width, height] = surface.size();
        let key = (
            [width, height],
            style.font_size,
            mode,
            lyrics_mode,
            note_size(style, width, height),
            style.letter_spacing,
            style.music_note,
        );
        let stale = self
            .layout
            .as_ref()
            .is_none_or(|rows| rows.key != key || rows.font_family != surface.font_family());
        if stale {
            self.layout = Some(Rows::new(surface, key, current));
        }
        // 只有逐字进度变化、且没有任何滑入动画时，才走局部重画：
        // 上一句、下一句、曲名歌手这些行在持久位图里保持原样。
        let partial = partial && !stale && self.slide.is_none() && self.pending.is_none();
        if let Some(rows) = &self.layout {
            if let Some(pending) = self.pending.take() {
                let new_slots = rows.rest_tops();
                let fallback = if pending.fallback > 0 {
                    pending.fallback
                } else {
                    rows.row_step()
                };
                let offsets = lyric_layout::slide_offsets(
                    &new_slots,
                    pending.old.as_ref(),
                    pending.direction,
                    fallback,
                );
                self.slide = Some(Slide {
                    start: pending.start,
                    offsets,
                });
            }
            let progress = if animate { current.progress } else { None };
            if partial && surface.can_partial_band() {
                if let Some(band) = rows.active_band() {
                    surface.mark_partial_band(band);
                    rows.draw_active(surface, style, progress);
                    return;
                }
            }
            let offsets = self.slide.as_ref().map_or([0; 3], |slide| slide.offsets);
            // 没有实际位移（例如同位置刷新）时不淡入也不跑时间曲线。
            let phase = if offsets.iter().all(|&offset| offset == 0) {
                0.0
            } else {
                self.phase(now)
            };
            rows.draw(surface, offsets, phase, style, progress);
        }
    }
}

type LayoutKey = ([i32; 2], i32, Display, LyricsMode, i32, i32, char);

struct Rows {
    key: LayoutKey,
    font_family: String,
    edge: i32,
    current: LyricRow,
    current_index: usize,
    prev: Option<LyricRow>,
    prev_index: Option<usize>,
    next: Option<LyricRow>,
    next_index: Option<usize>,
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
        let ([width, height], font, mode, _, icon, _, note) = key;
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
                    note,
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
                    note,
                )
            })
        };
        let prev = if !compact {
            current.prev.and_then(|index| neighbor(surface, index))
        } else {
            None
        };
        let next = if !compact {
            current.next.and_then(|index| neighbor(surface, index))
        } else {
            None
        };
        let prev_index = prev.as_ref().and_then(|_| current.prev);
        let next_index = next.as_ref().and_then(|_| current.next);
        Self {
            key,
            font_family: surface.font_family().into(),
            edge,
            current: current_row,
            current_index: current.index,
            prev,
            prev_index,
            next,
            next_index,
            active: current.active,
            show_lines: current.show_neighbors,
            metadata,
        }
    }

    fn gap(&self) -> i32 {
        let ([_, _], font, _, _, _, _, _) = self.key;
        (font / 3).max(4)
    }

    /// 没有可对齐的旧行时整叠滑入的距离：当前行高 + 行间距。
    fn row_step(&self) -> i32 {
        self.current.height + self.gap()
    }

    /// 三条槽位静止时的（曲句下标，顶边）：上一句、当前句、下一句。
    fn rest_tops(&self) -> [Option<(usize, i32)>; 3] {
        let (_, top) = self.current_area();
        let gap = self.gap();
        [
            self.prev
                .as_ref()
                .zip(self.prev_index)
                .map(|(row, index)| (index, top - row.height - gap)),
            Some((self.current_index, top)),
            self.next
                .as_ref()
                .zip(self.next_index)
                .map(|(_, index)| (index, top + self.current.height + gap)),
        ]
    }

    /// 当前行所占的行带（局部重画时只清空并重画这一块）。
    ///
    /// 行带覆盖当前行的全部绘制范围（正文、换行余下部分、原文/译文与音符），
    /// 上下各留一点描边环的余量；余量不超过行间距，不会碰到上一句/下一句。
    fn active_band(&self) -> Option<[i32; 4]> {
        let ([width, height], font, _, _, _, _, _) = self.key;
        let gap = (font / 3).max(4);
        let ring = |size: i32| crate::text_ring::ring_weights(size).radius;
        let pad = ring(self.current.size)
            .max(ring(self.current.detail_size))
            .max(ring(self.current.note_size))
            .saturating_add(1)
            .min(gap);
        let (_, top) = self.current_area();
        let band = [
            0,
            (top - pad).max(0),
            width,
            (top + self.current.height + pad).min(height),
        ];
        if band[0] >= band[2] || band[1] >= band[3] {
            return None;
        }
        Some(band)
    }

    /// 局部重画：只画当前行（其它行保持在持久位图里）。
    fn draw_active(&self, surface: &mut Surface, style: HudPanel, progress: Option<u16>) {
        let (area, top) = self.current_area();
        self.current
            .draw(surface, area, top, style, self.active, progress, 255);
    }

    fn header(&self) -> i32 {
        if self.metadata.height() > 0 {
            self.metadata.height() + self.edge
        } else {
            0
        }
    }

    /// 当前行的绘制区域与静止顶边。
    fn current_area(&self) -> ([i32; 4], i32) {
        let ([width, height], _, _, _, _, _, _) = self.key;
        let left = self.edge;
        let right = width - self.edge;
        let area = [left, self.edge + self.header(), right, height - self.edge];
        let top = lyric_layout::row_top(area[1], area[3], self.current.height, 0);
        (area, top)
    }

    fn draw(
        &self,
        surface: &mut Surface,
        offsets: [i32; 3],
        phase: f64,
        style: HudPanel,
        progress: Option<u16>,
    ) {
        let ([width, height], _, _, _, _, _, _) = self.key;
        let left = self.edge;
        let right = width - self.edge;
        self.metadata
            .draw(surface, [left, self.edge, right, height - self.edge], style);
        if !self.show_lines {
            return;
        }
        let area = [left, self.edge + self.header(), right, height - self.edge];
        let slots = self.rest_tops();
        let shift = |slot: usize| lyric_layout::slide_shift(offsets[slot], phase);
        if let (Some(prev), Some((_, top))) = (&self.prev, slots[0]) {
            prev.draw(surface, area, top + shift(0), style, false, None, 255);
        }
        let current_top = slots[1].map_or(area[1], |(_, top)| top + shift(1));
        let fade = if self.active {
            lyric_layout::slide_opacity(phase)
        } else {
            255
        };
        self.current.draw(
            surface,
            area,
            current_top,
            style,
            self.active,
            progress,
            fade,
        );
        if let (Some(next), Some((_, top))) = (&self.next, slots[2]) {
            next.draw(surface, area, top + shift(2), style, false, None, 255);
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

fn draw_single_line(
    surface: &mut Surface,
    cue: &Cue,
    style: HudPanel,
    mode: Display,
    progress: Option<u16>,
) {
    let font = style.font_size;
    let note = style.music_note;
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
    let note_width = surface.music_note_width(icon, note);
    let gap = if icon > 0 {
        surface.music_note_gap(font, true)
    } else {
        0
    };
    // 行尾也要放一个音符（♪ 文本 ♪），可用宽度里同样要扣掉尾音符的槽位。
    let trail = if icon > 0 { gap + note_width } else { 0 };
    let available = (width - edge * 2 - note_width - gap - trail).max(0);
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
        note,
    );
    // 单行模式同样逐字高亮：progress 按整行（rows = 1）线性切分。
    surface.lyric_text(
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
        progress,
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
    // 行尾音符：紧贴整行（含原文）末尾，与前置音符同一字号、同色。
    if icon > 0 {
        let trail_left = left + note_width + gap + text_width + detail_total + gap;
        surface.music_note(
            [trail_left, 0, trail_left + note_width, height],
            icon,
            style.paint.prefix.bgra(ACTIVE, 255),
            note,
        );
    }
}

fn lyric_text(cue: &Cue, mode: Display) -> (String, String) {
    let source = crate::lyric_text::display_text(cue.source.trim());
    let translated = crate::lyric_text::display_text(cue.translation.trim());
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

#[derive(Default)]
struct LyricRow {
    /// 首行文字（音符行）或整块文字（普通行）。
    main: Vec<u16>,
    /// 后续行文字：只有音符行才有，普通行整块放在 `main` 里。
    rest: Vec<u16>,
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
        note: char,
    ) -> Self {
        let (primary, original) = lyric_text(cue, mode);
        let source = encode(&primary);
        let detail = if strong {
            encode(&original)
        } else {
            Vec::new()
        };
        let detail_size = (size * 7 / 10).max(9);
        // 主文本能占的高度：先给下方的原文/译文留位置，再压一道 4 行的上限。
        let max_main = (available.max(size) - if detail.is_empty() { 0 } else { detail_size })
            .max(size.min(available.max(1)));
        let budget = max_main.min((size * 4).max(note_size));

        let note = if note_size > 0 && !source.is_empty() {
            let width_note = surface.music_note_width(note_size, note);
            let gap = surface.music_note_gap(size, strong);
            Some(InlineLine::measure(
                surface,
                &source,
                width,
                size,
                strong,
                [width_note, note_size],
                gap,
                // 行尾再放一个同样大小的音符：♪ 文本 ♪
                width_note,
            ))
        } else {
            None
        };

        // 可见行数：排版给出真实行数 N，按可用高度算能放下几行 M，文本截断到 M 行。
        // 截断切在行边界上，不会把半个字切掉；面板变高变矮时只有 M 会变。
        // 再按实测高度校验一遍：平均行高四舍五入后多算的一行会让整行超出可用高度，
        // 被 Rows 夹到可见区上方而整句消失。
        let (main, rest, main_height) = match &note {
            Some(line) => {
                // 音符行：首行独占一行，剩余高度再放若干行后续文字。
                let first = source[..line.first_end].to_vec();
                let first_height = line.first_height();
                let tail = &source[line.rest_start..];
                let rows = surface.text_rows(tail, width, size, strong, CENTER | WRAP);
                let fit = lyric_layout::fit_to_height(
                    rows.count,
                    rows.row_height,
                    budget - first_height,
                    0,
                    |count| {
                        if count == 0 {
                            0
                        } else {
                            let rest = lyric_layout::truncate_rows(tail, &rows.ends, count);
                            surface.measure(&rest, width, size, strong, CENTER | WRAP)
                        }
                    },
                );
                let rest = lyric_layout::truncate_rows(tail, &rows.ends, fit);
                let rest_height = if rest.is_empty() {
                    0
                } else {
                    surface.measure(&rest, width, size, strong, CENTER | WRAP)
                };
                (first, rest, first_height + rest_height)
            }
            None => {
                let rows = surface.text_rows(&source, width, size, strong, CENTER | WRAP);
                let fit =
                    lyric_layout::fit_to_height(rows.count, rows.row_height, budget, 1, |count| {
                        let main = lyric_layout::truncate_rows(&source, &rows.ends, count);
                        surface.measure(&main, width, size, strong, CENTER | WRAP)
                    });
                let main = lyric_layout::truncate_rows(&source, &rows.ends, fit);
                let main_height = surface.measure(&main, width, size, strong, CENTER | WRAP);
                (main, Vec::new(), main_height)
            }
        };
        let detail_height = surface
            .with_original(|surface| {
                surface.measure(&detail, width, detail_size, false, CENTER | WRAP)
            })
            .min((available - main_height).max(0))
            .min(detail_size * 3);
        Self {
            main,
            rest,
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
        progress: Option<u16>,
        fade: u8,
    ) {
        if (self.main.is_empty() && self.rest.is_empty()) || top < area[1] || top >= area[3] {
            return;
        }
        let [left, _, right, bottom] = area;
        let split = (top + self.main_height).min(bottom);
        let ink = style.paint.body;
        let scale =
            |alpha: u8| -> u8 { ((u16::from(alpha) * u16::from(fade) + 127) / 255).min(255) as u8 };
        let color = ink.bgra(
            if active { ACTIVE } else { NEIGHBOR },
            scale(if active { 255 } else { 170 }),
        );
        if let Some(note) = &self.note {
            let [prefix, line, trail, rest] = note.bounds([left, top, right, split]);
            // 进度按**可见**字符数拆成首段/次段：首段唱到哪儿，次段接着唱。
            // 面板只放得下一行时次段为空，整体进度全部落在首段，这一行从头扫到尾。
            let (first_progress, rest_progress) = progress.map_or((None, None), |percent| {
                let (head, tail) =
                    lyric_layout::split_progress(percent, self.main.len(), self.rest.len());
                (Some(head), Some(tail))
            });
            let note_color = style.paint.prefix.bgra(ACTIVE, fade);
            surface.music_note(prefix, self.note_size, note_color, style.music_note);
            surface.lyric_text(
                &self.main,
                line,
                self.size,
                self.strong,
                LEFT | SINGLE | MIDDLE,
                color,
                first_progress,
            );
            // 尾音符：紧贴首行文字末尾，不参与逐字变暗。
            surface.music_note(trail, self.note_size, note_color, style.music_note);
            if !self.rest.is_empty() {
                surface.lyric_text(
                    &self.rest,
                    rest,
                    self.size,
                    self.strong,
                    CENTER | WRAP,
                    color,
                    rest_progress,
                );
            }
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
                ink.bgra(DETAIL, scale(205)),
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
