use super::alpha::{InlineLine, Surface, CENTER, LEFT, MIDDLE, SINGLE, WRAP};
use crate::{
    caption_timing::reading_time,
    hud_layout::{HudPanel, Module},
    lyric_layout::{self, InkInset},
    radio::{Cue, Lyrics},
    Display, LyricsMode,
};
use std::time::{Duration, Instant};

/// 换句滚动时长：与上游 `Behavior on scrollIndex` 的 380ms 一致。
const SLIDE: Duration = Duration::from_millis(lyric_layout::SCROLL_DURATION_MS);
const SCROLL_HOLD: Duration = Duration::from_millis(1400);
const ACTIVE: [u8; 3] = Module::Lyrics.default_inks()[1];
const DETAIL: [u8; 3] = [216, 222, 218];
const NEIGHBOR: [u8; 3] = [169, 182, 174];
/// 当前句在五行槽位（-2..=+2）里的槽位号。
const CURRENT_SLOT: i32 = 0;

/// 位置预览等比缩小时，按缩放千分比换算绝对下限（游戏内 `permille == 1000`
/// 原样返回）。否则缩略图里的 9/10px 下限会把标题、邻居行撑得比正文还大。
fn preview_min(permille: i32, value: i32) -> i32 {
    if permille == 1000 {
        return value;
    }
    let scaled = (i64::from(value) * i64::from(permille.max(1)) + 500) / 1000;
    scaled.max(1) as i32
}

/// 已解析好的换句滚动：所有行共享一个滚动标量，行距用同一时长过渡。
struct Slide {
    start: Instant,
    /// 起点滚动标量（行号，实数）；终点恒为 0（新布局的当前句）。
    from_scroll: f64,
    /// 起点/终点统一行距（像素，实数）：换句时按 InOutCubic 过渡。
    from_step: f64,
    to_step: f64,
}

/// 刚发生换句、还没拿到新布局时的滚动快照。
struct PendingSlide {
    start: Instant,
    /// 切换瞬间旧布局真正画在屏上的五行槽位与滚动状态。
    old: Option<ScrollSnapshot>,
    /// +1 往后翻（歌词向上走），-1 往前翻。
    direction: i32,
}

/// 旧布局的五行快照（槽位 -2..=+2 的曲句下标）与当前滚动状态。
struct ScrollSnapshot {
    indices: [Option<usize>; 5],
    scroll: f64,
    step: f64,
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
    /// 上一帧的实际呈现模式（单行/多行）：由 `draw` 按真实面板高度判定，
    /// `update` 用它决定还要不要跑换句滑动。
    mode: Option<LyricsMode>,
    /// 上一帧的多行布局是不是 compact（面板放不下邻居行、没有可滚的行）。
    compact: bool,
    /// 上一帧实际画出来的歌词文字行数（位置预览的「可显示 N 行」读数用）。
    drawn_lines: i32,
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
        // 「是否单行」看上一帧判定出来的实际模式：单行、或多行布局已经 compact
        // （面板放不下邻居行、没有可滚的行）时都不跑换句滑动——否则面板被拉矮
        // 之后仍会看到整块歌词上下滑一格的残影。
        let effective = self.mode.unwrap_or(mode);
        let scrolling = effective == LyricsMode::Scroll && !self.compact;
        if !scrolling {
            // 单行/无行可滚：不留上一帧的滚动状态，换句时不会带出半帧位移。
            self.slide = None;
            self.pending = None;
        }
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
            let slide = animate && scrolling && next.is_some();
            let same_song = self
                .current
                .as_ref()
                .zip(next.as_ref())
                .is_some_and(|(old, new)| old.song.id == new.song.id);
            let direction = match (&self.current, &next) {
                (Some(old), Some(new)) if same_song && new.index < old.index => -1,
                _ => 1,
            };
            // 同歌时记录旧布局五行槽位与当前滚动状态（含正在进行的滚动），
            // 新画面从旧状态继续滚；换歌或首次出现则没有可对齐的旧行。
            let old = if slide && same_song {
                let (scroll, step) = self.scroll_now(now);
                self.layout.as_ref().map(|rows| ScrollSnapshot {
                    indices: rows.slot_indices(),
                    scroll,
                    step,
                })
            } else {
                None
            };
            self.pending = slide.then_some(PendingSlide {
                start: now,
                old,
                direction,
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
        self.partial =
            scrolling && progress_changed && self.slide.is_none() && self.pending.is_none();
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

    /// 当前滚动已经走过的比例：0 = 起点，1 = 落点（无滚动时为 1）。
    fn slide_progress(&self, now: Instant) -> f64 {
        self.slide.as_ref().map_or(1.0, |slide| {
            lyric_layout::scroll_progress(
                now.saturating_duration_since(slide.start).as_secs_f64(),
                SLIDE.as_secs_f64(),
            )
        })
    }

    /// 当前画在屏上的滚动状态（滚动标量，实际行距像素）。
    ///
    /// 换句打断正在进行的滚动时，用它作为新滚动的起点，第一帧位置不跳。
    fn scroll_now(&self, now: Instant) -> (f64, f64) {
        match &self.slide {
            Some(slide) => {
                let progress = self.slide_progress(now);
                (
                    lyric_layout::scroll_position(slide.from_scroll, 0.0, progress),
                    lyric_layout::scroll_step(slide.from_step, slide.to_step, progress)
                        .round()
                        .max(1.0),
                )
            }
            None => (0.0, self.layout.as_ref().map_or(0.0, Rows::row_step)),
        }
    }

    /// 上一帧实际画出的歌词文字行数（标题/歌手不计入歌词行）。
    pub(crate) fn drawn_lines(&self) -> i32 {
        self.drawn_lines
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
        self.drawn_lines = 0;
        let partial = self.partial;
        self.partial = false;
        let Some(current) = &self.current else { return };
        let [width, height] = surface.size();
        let font = style.font_size;
        // 「是否单行」只判一次（`lyric_layout::effective_mode`）：设置里的单行模式，
        // 或多行面板被压到放不下第二行时，都走同一条单行绘制路径。
        // 字号固定为 font、前后音符与原文照常画，不会在 compact 的临界点被压小再跳回。
        let effective = lyric_layout::effective_mode(lyrics_mode, height, font);
        // 多行布局矮到放不下邻居行时没有可滚的行：换句不再上下滑动。
        let edge = (font / 3).max(preview_min(style.preview_scale_permille, 4));
        let wide = (width - edge * 2).max(1);
        let compact = lyric_layout::compact_layout(height, wide, font);
        // 实际模式变了（面板被拉高/压矮）：丢掉滚动状态，切回来时整帧重建，
        // 不会出现半帧跳变。
        if self.mode != Some(effective) || self.compact != compact {
            self.mode = Some(effective);
            self.compact = compact;
            self.slide = None;
            self.pending = None;
            self.layout = None;
        }
        if effective == LyricsMode::SingleLine {
            // 单行画进的是同一个持久位图：丢掉 Scroll 布局缓存，切回多行时
            // 必须整帧重建，不能拿旧布局做局部行带重画。
            self.layout = None;
            self.slide = None;
            self.pending = None;
            if let Some(cue) = current.song.cues.get(current.index) {
                let progress = if animate { current.progress } else { None };
                draw_single_line(surface, cue, style, mode, progress);
                self.drawn_lines = 1;
            }
            return;
        }
        let key = (
            [width, height],
            style.font_size,
            mode,
            lyrics_mode,
            note_size(style, width, height),
            style.letter_spacing,
            style.music_note,
            style.preview_scale_permille,
        );
        let stale = self
            .layout
            .as_ref()
            .is_none_or(|rows| rows.key != key || rows.font_family != surface.font_family());
        if stale {
            self.layout = Some(Rows::new(surface, key, current));
        }
        // 只有逐字进度变化、且没有任何滚动动画时，才走局部重画：
        // 上一句、下一句、曲名歌手这些行在持久位图里保持原样。
        let partial = partial && !stale && self.slide.is_none() && self.pending.is_none();
        if let Some(rows) = &self.layout {
            if let Some(pending) = self.pending.take() {
                let to_step = rows.row_step();
                let (from_scroll, from_step) = match &pending.old {
                    Some(old) => {
                        // 新当前句在旧布局的槽位（-2..=2）；按旧滚动标量让它在
                        // 第一帧维持原相位，换句打断滚动时位置也不跳。
                        let old_slot = old
                            .indices
                            .iter()
                            .position(|&index| index == Some(rows.current_index))
                            .map(|slot| slot as i32 - 2);
                        let scroll = old_slot.map_or_else(
                            || lyric_layout::scroll_from_direction(pending.direction),
                            |slot| lyric_layout::scroll_from_slot(slot, old.scroll),
                        );
                        (scroll, old.step.max(1.0))
                    }
                    None => (
                        lyric_layout::scroll_from_direction(pending.direction),
                        to_step,
                    ),
                };
                // 起点与落点一致（同位置刷新）时不需要跑时间曲线。
                if from_scroll.abs() > 1e-9 || (from_step - to_step).abs() > 0.5 {
                    self.slide = Some(Slide {
                        start: pending.start,
                        from_scroll,
                        from_step,
                        to_step,
                    });
                }
            }
            let progress = if animate { current.progress } else { None };
            if partial && surface.can_partial_band() {
                if let Some(band) = rows.active_band() {
                    surface.mark_partial_band(band);
                    rows.draw_active(surface, style, progress);
                    self.drawn_lines = rows.current.lines.max(1);
                    return;
                }
            }
            let frame = self.slide.as_ref().map(|slide| {
                let progress = self.slide_progress(now);
                (
                    lyric_layout::scroll_position(slide.from_scroll, 0.0, progress),
                    lyric_layout::scroll_step(slide.from_step, slide.to_step, progress),
                )
            });
            let (scroll, step) = frame.unwrap_or((0.0, rows.row_step()));
            self.drawn_lines = rows.draw(surface, scroll, step, style, progress);
        }
    }
}

type LayoutKey = ([i32; 2], i32, Display, LyricsMode, i32, i32, char, i32);

struct Rows {
    key: LayoutKey,
    font_family: String,
    edge: i32,
    current: LyricRow,
    current_index: usize,
    /// 槽位 -1 / +1：上一句、下一句。
    prev: Option<(usize, LyricRow)>,
    next: Option<(usize, LyricRow)>,
    /// 槽位 -2 / +2：离场的上一句 / 进入的下一句（相位 ±2 时不可见，
    /// 换句滚动时从这里淡入淡出，避免三行窗口边缘的行瞬间出现/消失）。
    outer_prev: Option<(usize, LyricRow)>,
    outer_next: Option<(usize, LyricRow)>,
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
    fn new(surface: &mut Surface, current: &Lyrics, width: i32, font: i32, permille: i32) -> Self {
        let encode = |text: &str| text.trim().encode_utf16().take(160).collect::<Vec<_>>();
        let title = encode(&current.song.title);
        let artist = encode(&current.song.artist);
        let title_size = (font * 3 / 4).max(preview_min(permille, 9));
        let artist_size = (font * 3 / 5).max(preview_min(permille, 8));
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
        let ([width, height], font, mode, _, icon, _, note, permille) = key;
        let edge = (font / 3).max(preview_min(permille, 4));
        let wide = (width - edge * 2).max(1);
        // compact 的判定与换句滑动共用同一套口径（`lyric_layout::compact_layout`）：
        // 排成 compact 就没有邻居行可滚，换句时也不该再上下滑动。
        let compact = lyric_layout::compact_layout(height, wide, font);
        let metadata = if !compact || !current.show_neighbors {
            SongMetadata::new(surface, current, wide, font, permille)
        } else {
            SongMetadata::default()
        };
        let header = metadata.height() + if metadata.height() > 0 { edge } else { 0 };
        let body = (height - 2 * edge - header).max(1);
        let main_size = if compact {
            font.min((body / 2).max(preview_min(permille, 10)))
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
                    permille,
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
                    (font * 4 / 5).max(preview_min(permille, 10)),
                    false,
                    0,
                    note,
                    permille,
                )
            })
        };
        // 找到前后各两条有文字的曲句：±1 与 Lyrics.prev/next 一致，±2 用于滚动
        // 进出窗口时的淡入淡出（上游按曲句号把远处行留在模型里，动画只动标量）。
        let outer_prev_index = current.prev.and_then(|prev| {
            (0..prev)
                .rev()
                .find(|&index| has_lyric_text(&current.song.cues[index]))
        });
        let outer_next_index = current.next.and_then(|next| {
            ((next + 1)..current.song.cues.len())
                .find(|&index| has_lyric_text(&current.song.cues[index]))
        });
        let prev = if !compact {
            current
                .prev
                .and_then(|index| neighbor(surface, index).map(|row| (index, row)))
        } else {
            None
        };
        let next = if !compact {
            current
                .next
                .and_then(|index| neighbor(surface, index).map(|row| (index, row)))
        } else {
            None
        };
        // 外侧两行只在多行布局且显示邻居时才有意义（相位 ±2 平时不可见）。
        let outer_prev = if !compact && current.show_neighbors {
            outer_prev_index.and_then(|index| neighbor(surface, index).map(|row| (index, row)))
        } else {
            None
        };
        let outer_next = if !compact && current.show_neighbors {
            outer_next_index.and_then(|index| neighbor(surface, index).map(|row| (index, row)))
        } else {
            None
        };
        Self {
            key,
            font_family: surface.font_family().into(),
            edge,
            current: current_row,
            current_index: current.index,
            prev,
            next,
            outer_prev,
            outer_next,
            active: current.active,
            show_lines: current.show_neighbors,
            metadata,
        }
    }

    fn gap(&self) -> i32 {
        let ([_, _], font, _, _, _, _, _, permille) = self.key;
        (font / 3).max(preview_min(permille, 4))
    }

    /// 槽位 `slot`（-2..=2）对应的（曲句下标，行）。
    fn slot_row(&self, slot: i32) -> Option<(usize, &LyricRow)> {
        match slot {
            -2 => self.outer_prev.as_ref().map(|(index, row)| (*index, row)),
            -1 => self.prev.as_ref().map(|(index, row)| (*index, row)),
            0 => Some((self.current_index, &self.current)),
            1 => self.next.as_ref().map(|(index, row)| (*index, row)),
            2 => self.outer_next.as_ref().map(|(index, row)| (*index, row)),
            _ => None,
        }
    }

    /// 五行槽位（-2..=+2）各自的曲句下标。
    fn slot_indices(&self) -> [Option<usize>; 5] {
        std::array::from_fn(|slot| self.slot_row(slot as i32 - 2).map(|(index, _)| index))
    }

    /// 统一行距（中心到中心）：当前句与邻居句高度的平均再加行间距。
    ///
    /// 与上游 `rowHeight` 同口径；没有邻居时退化为当前行高 + 间距。
    fn row_step(&self) -> f64 {
        let neighbor = [self.prev.as_ref(), self.next.as_ref()]
            .into_iter()
            .flatten()
            .map(|(_, row)| row.height)
            .max()
            .unwrap_or(self.current.height);
        lyric_layout::row_step(self.current.height, neighbor, self.gap())
    }

    /// 当前行所占的行带（局部重画时只清空并重画这一块）。
    ///
    /// 行带覆盖当前行的全部绘制范围（正文、换行余下部分、原文/译文与音符），
    /// 上下各留一点描边环的余量；余量不超过行间距，不会碰到上一句/下一句。
    fn active_band(&self) -> Option<[i32; 4]> {
        let ([width, height], font, _, _, _, _, _, permille) = self.key;
        let gap = (font / 3).max(preview_min(permille, 4));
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
        // 静止时中心行相位 0：透明度为 1；未开唱（间奏）时沿用 170 的暗度。
        let fade = if self.active { 255 } else { 170 };
        self.current
            .draw(surface, area, top, style, self.active, progress, fade);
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
        let ([width, height], _, _, _, _, _, _, _) = self.key;
        let left = self.edge;
        let right = width - self.edge;
        let area = [left, self.edge + self.header(), right, height - self.edge];
        let top = lyric_layout::row_top(area[1], area[3], self.current.height, 0);
        (area, top)
    }

    /// 按共享滚动标量画五行槽位（槽位 -2..=+2）。
    ///
    /// 所有行的位置只由 `scroll` 和统一行距 `step` 决定：`wheel_offsets` 给出
    /// 中心行偏移与整像素行距，槽位 `slot` 再加 `slot * step`。因此换句时整列
    /// 等距、同速平移；透明度按上游 `wheelPhase` 公式随相位变化，±2 处为 0。
    fn draw(
        &self,
        surface: &mut Surface,
        scroll: f64,
        step: f64,
        style: HudPanel,
        progress: Option<u16>,
    ) -> i32 {
        let ([width, height], _, _, _, _, _, _, _) = self.key;
        let left = self.edge;
        let right = width - self.edge;
        self.metadata
            .draw(surface, [left, self.edge, right, height - self.edge], style);
        if !self.show_lines {
            return 0;
        }
        let area = [left, self.edge + self.header(), right, height - self.edge];
        let (_, current_top) = self.current_area();
        // 静止中心行的中心 y：其它行按统一行距围绕它上下排。
        let center = f64::from(current_top) + f64::from(self.current.height) / 2.0;
        let (base, step_px) = lyric_layout::wheel_offsets(scroll, step);
        let mut visible_lines = 0i32;
        let draw_rows = |surface: &mut Surface| {
            // 从最外侧画到当前句，当前句压在最上层。
            for slot in [-2, -1, 0, 1, 2] {
                let Some((_, row)) = self.slot_row(slot) else {
                    continue;
                };
                let phase = lyric_layout::wheel_phase(f64::from(slot), scroll);
                let fade = if slot == CURRENT_SLOT {
                    let opacity = lyric_layout::wheel_opacity(phase)
                        * if self.active { 1.0 } else { 170.0 / 255.0 };
                    (opacity * 255.0).round() as u8
                } else {
                    lyric_layout::wheel_alpha(phase)
                };
                if fade == 0 {
                    continue;
                }
                let offset = lyric_layout::slot_offset(base, step_px, slot);
                let top = (center + f64::from(offset) - f64::from(row.height) / 2.0).round() as i32;
                let row_progress = if slot == CURRENT_SLOT { progress } else { None };
                if row.lines > 0
                    && top + row.height > area[1]
                    && top < area[3]
                    && row.draw(
                        surface,
                        area,
                        top,
                        style,
                        slot == CURRENT_SLOT && self.active,
                        row_progress,
                        fade,
                    )
                {
                    visible_lines += row.lines;
                }
            }
        };
        // 滚出歌词区的行按可见区上下边裁切（上游 viewport.clip），避免压到标题/歌手。
        surface.with_vertical_text_clip([area[1], area[3]], draw_rows);
        visible_lines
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
    let edge = (font / 3).max(preview_min(style.preview_scale_permille, 4));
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
    let original_size = (font * 4 / 5)
        .max(preview_min(style.preview_scale_permille, 8))
        .min(font);
    let detail_gap = (font / 3).max(preview_min(style.preview_scale_permille, 4));
    let detail_budget = available - text_width - detail_gap;
    let detail_width = if !original.is_empty() && detail_budget >= original_size * 2 {
        surface
            .with_original(|surface| surface.text_width(&original, original_size, false))
            .min(detail_budget)
    } else {
        0
    };
    // 音符与文字的视觉空隙按字形 ink 边缘对齐 gap（与多行音符行同一套公式）：
    // 前置音符 ink 右缘 → 主文字 ink 左缘、末尾文字 ink 右缘 → 尾音符 ink 左缘
    // 都是 gap；没有音符（icon == 0）时退回原 advance 口径，居中方式不变。
    let (note_ink, primary_ink, detail_ink) = if icon > 0 {
        let note_ink = surface.music_note_ink(icon, note).sanitized(note_width);
        let primary_ink = surface
            .text_ink(&primary, font, true, text_width, LEFT | SINGLE | MIDDLE)
            .sanitized(text_width);
        let detail_ink = if detail_width > 0 {
            surface
                .with_original(|surface| {
                    surface.text_ink(
                        &original,
                        original_size,
                        false,
                        detail_width,
                        LEFT | SINGLE | MIDDLE,
                    )
                })
                .sanitized(detail_width)
        } else {
            InkInset::default()
        };
        (note_ink, primary_ink, detail_ink)
    } else {
        (
            InkInset::default(),
            InkInset::default(),
            InkInset::default(),
        )
    };
    let note_ink_width = note_ink.ink_width(note_width);
    let primary_ink_width = primary_ink.ink_width(text_width);
    // 主文字 ink 左缘到最后一块文字 ink 右缘的视觉宽度（原文几何保持原样）。
    let middle_visual = if detail_width > 0 {
        primary_ink_width
            + primary_ink.right
            + detail_gap
            + detail_ink.left
            + detail_ink.ink_width(detail_width)
    } else {
        primary_ink_width
    };
    let total_visual = if icon > 0 {
        note_ink_width + gap + middle_visual + gap + note_ink_width
    } else {
        middle_visual
    };
    let ink_left = edge + ((width - edge * 2 - total_visual) / 2).max(0);
    let lead_left = if icon > 0 {
        ink_left - note_ink.left
    } else {
        ink_left
    };
    let primary_left = if icon > 0 {
        ink_left + note_ink_width + gap - primary_ink.left
    } else {
        ink_left
    };
    let detail_left = primary_left + text_width + detail_gap;
    // 末尾文字 ink 右缘 + gap = 尾音符 ink 左缘；反推尾音符完整槽位的左边界。
    let last_ink_right = if detail_width > 0 {
        detail_left + detail_width - detail_ink.right
    } else {
        primary_left + text_width - primary_ink.right
    };
    let trail_left = last_ink_right + gap - note_ink.left;
    if icon > 0 {
        surface.music_note(
            [lead_left, 0, lead_left + note_width, height],
            icon,
            style.paint.prefix.bgra(ACTIVE, 255),
            note,
        );
    }
    // 单行模式同样逐字高亮：progress 按整行（rows = 1）线性切分。
    surface.lyric_text(
        &primary,
        [primary_left, 0, primary_left + text_width, height],
        font,
        true,
        LEFT | SINGLE | MIDDLE,
        style.paint.body.bgra(ACTIVE, 255),
        progress,
    );
    if detail_width > 0 {
        surface.with_original(|surface| {
            // 原文副行与主行同一进度逐字（双语时中英文一起扫）。
            surface.lyric_text(
                &original,
                [detail_left, 0, detail_left + detail_width, height],
                original_size,
                false,
                LEFT | SINGLE | MIDDLE,
                style.paint.body.bgra(DETAIL, 205),
                progress,
            );
        });
    }
    // 行尾音符：紧贴整行（含原文）末尾，与前置音符同一字号、同色。
    if icon > 0 {
        surface.music_note(
            [trail_left, 0, trail_left + note_width, height],
            icon,
            style.paint.prefix.bgra(ACTIVE, 255),
            note,
        );
    }
}

/// 曲句是否含有可显示的文字（与 `radio.rs` 的判定一致）。
fn has_lyric_text(cue: &Cue) -> bool {
    !crate::lyric_text::display_text(cue.source.trim()).is_empty()
        || !crate::lyric_text::display_text(cue.translation.trim()).is_empty()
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
    /// 这一行实际画出来的文字行数（主文本折行 + 可见原文行）。
    lines: i32,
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
        permille: i32,
    ) -> Self {
        let (primary, original) = lyric_text(cue, mode);
        let source = encode(&primary);
        let detail = if strong {
            encode(&original)
        } else {
            Vec::new()
        };
        let detail_size = (size * 7 / 10).max(preview_min(permille, 9));
        // 主文本能占的高度：先给下方的原文/译文留位置，再压一道 4 行的上限。
        let max_main = (available.max(size) - if detail.is_empty() { 0 } else { detail_size })
            .max(size.min(available.max(1)));
        let budget = max_main.min((size * 4).max(note_size));

        let note = if note_size > 0 && !source.is_empty() {
            let width_note = surface.music_note_width(note_size, note);
            // 音符字形在槽位（advance 宽、居中绘制）里的 ink 内缩：前后槽位按
            // ink 边缘贴齐 gap，左右视觉空隙相等（取不到度量时退回 advance 口径）。
            let note_ink = surface
                .music_note_ink(note_size, note)
                .sanitized(width_note);
            let gap = surface.music_note_gap(size, strong);
            Some(InlineLine::measure_inked(
                surface,
                &source,
                width,
                size,
                strong,
                [width_note, note_size],
                note_ink,
                gap,
                // 行尾再放一个同样大小的音符：♪ 文本 ♪
                width_note,
                note_ink,
            ))
        } else {
            None
        };

        // 可见行数：排版给出真实行数 N，按可用高度算能放下几行 M，文本截断到 M 行。
        // 截断切在行边界上，不会把半个字切掉；面板变高变矮时只有 M 会变。
        // 再按实测高度校验一遍：平均行高四舍五入后多算的一行会让整行超出可用高度，
        // 被 Rows 夹到可见区上方而整句消失。
        let (main, rest, main_height, main_lines) = match &note {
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
                let lines =
                    i32::from(!first.is_empty()) + if rest.is_empty() { 0 } else { fit.max(1) };
                (first, rest, first_height + rest_height, lines)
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
                let lines = if main.is_empty() { 0 } else { fit.max(1) };
                (main, Vec::new(), main_height, lines)
            }
        };
        let detail_height = surface
            .with_original(|surface| {
                surface.measure(&detail, width, detail_size, false, CENTER | WRAP)
            })
            .min((available - main_height).max(0))
            .min(detail_size * 3);
        let detail_lines = if detail.is_empty() || detail_height <= 0 {
            0
        } else {
            surface.with_original(|surface| {
                let rows = surface.text_rows(&detail, width, detail_size, false, CENTER | WRAP);
                lyric_layout::rows_that_fit(rows.count, rows.row_height, detail_height).max(1)
            })
        };
        Self {
            main,
            rest,
            detail,
            size,
            detail_size,
            main_height,
            height: main_height + detail_height,
            lines: main_lines + detail_lines,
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
    ) -> bool {
        // 滚动时行可以只露出一部分：按上下边相交判定，再由调用方的纵向裁剪
        // （`with_vertical_text_clip`）把超出歌词区的部分裁掉，离开/进入时平滑淡出。
        if (self.main.is_empty() && self.rest.is_empty())
            || top + self.height <= area[1]
            || top >= area[3]
        {
            return false;
        }
        let [left, _, right, bottom] = area;
        let split = (top + self.main_height).min(bottom);
        let ink = style.paint.body;
        let scale =
            |alpha: u8| -> u8 { ((u16::from(alpha) * u16::from(fade) + 127) / 255).min(255) as u8 };
        // `fade` 就是该行最终透明度（0..=255），由滚动相位公式算出；active 只决定颜色。
        let color = ink.bgra(if active { ACTIVE } else { NEIGHBOR }, fade);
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
            // 原文副行与主行同一进度逐字（双语时中英文一起扫）。
            surface.lyric_text(
                &self.detail,
                [left, split, right, (top + self.height).min(bottom)],
                self.detail_size,
                false,
                CENTER | WRAP,
                ink.bgra(DETAIL, scale(205)),
                progress,
            );
        });
        true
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
