//! Native shaping and grayscale glyph masks for the layered Windows HUD.

use super::alpha::{CENTER, MIDDLE, RIGHT, SINGLE, WRAP};
use crate::{AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY};
use std::{
    cell::RefCell, collections::VecDeque, os::windows::ffi::OsStrExt, path::Path, rc::Rc,
    sync::OnceLock,
};
use windows::{
    core::{w, Interface, PCWSTR},
    Win32::{
        Foundation::{BOOL, RECT},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
    },
};

const CJK: &str = crate::settings::RECOMMENDED_FONT_FAMILY;
const LATIN: &str = crate::settings::RECOMMENDED_LATIN_FONT_FAMILY;
const SYMBOL: &str = "Segoe UI Symbol";
const FONT_FILES: [&str; 5] = [
    "SourceHanSansSC-Regular.otf",
    "SourceHanSansSC-Medium.otf",
    "RobotoCondensed-Regular.ttf",
    "RobotoCondensed-Medium.ttf",
    "RobotoCondensed-Italic.ttf",
];
static FONT_DIRECTORY: OnceLock<std::path::PathBuf> = OnceLock::new();

thread_local! {
    static ENGINE: Option<Rc<Engine>> = Engine::new().map(Rc::new);
}

/// 「自动（中英分开）」与两款随包字体走同一条路：中文思源黑体、英文与数字
/// Roboto Condensed。设置里把字体钉成思源黑体时，混排里的英文仍然换用窄体。
pub(crate) fn bundled_pair(family: &str) -> bool {
    family == AUTO_FONT_FAMILY
        || family.eq_ignore_ascii_case(CJK)
        || family.eq_ignore_ascii_case(LATIN)
}

pub fn initialize_hud_fonts(directory: &Path) {
    let _ = FONT_DIRECTORY.set(directory.join("HearClear-fonts"));
}

pub(super) fn engine() -> Option<Rc<Engine>> {
    ENGINE.with(Option::clone)
}

pub(super) fn has_east_asian_text(text: &[u16]) -> bool {
    char::decode_utf16(text.iter().copied())
        .filter_map(std::result::Result::ok)
        .any(|c| {
            matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af
            | 0xf900..=0xfaff | 0x20000..=0x323af)
        })
}

fn latin_runs(text: &[u16]) -> impl Iterator<Item = DWRITE_TEXT_RANGE> + '_ {
    let mut cursor = 0;
    let latin = |unit| matches!(unit, 0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a | 0xc0..=0x24f);
    std::iter::from_fn(move || {
        let start = cursor + text[cursor..].iter().position(|&unit| latin(unit))?;
        cursor = start
            + text[start..]
                .iter()
                .take_while(|&&unit| latin(unit))
                .count();
        Some(DWRITE_TEXT_RANGE {
            startPosition: start as u32,
            length: (cursor - start) as u32,
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Style<'a> {
    pub family: &'a str,
    pub size: i32,
    pub bold: bool,
    pub italic: bool,
    pub spacing: i32,
    /// 上游状态卡：整张卡用同一种字体，拉丁字符不换成 Roboto Condensed。
    pub latin_split: bool,
}

struct Layout {
    text: Vec<u16>,
    family: String,
    size: i32,
    bold: bool,
    italic: bool,
    spacing: i32,
    latin_split: bool,
    bounds: [i32; 2],
    flags: u32,
    trim: bool,
    layout: IDWriteTextLayout,
}

impl Layout {
    fn matches(
        &self,
        text: &[u16],
        bounds: [i32; 2],
        style: Style<'_>,
        flags: u32,
        trim: bool,
    ) -> bool {
        self.text == text
            && self.family == style.family
            && self.size == style.size
            && self.bold == style.bold
            && self.italic == style.italic
            && self.spacing == style.spacing
            && self.latin_split == style.latin_split
            && self.bounds == bounds
            && self.flags == flags
            && self.trim == trim
    }
}

/// 一行的边界：文本里这一行从 `start` 到 `end`（UTF-16 下标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LineSpan {
    pub start: usize,
    pub end: usize,
}

struct Target {
    dc: ID2D1DCRenderTarget,
    white: ID2D1SolidColorBrush,
}

pub(super) struct Engine {
    write: IDWriteFactory,
    two_d: ID2D1Factory,
    fonts: Option<IDWriteFontCollection>,
    system: Option<IDWriteFontCollection>,
    bundled_cjk: bool,
    bundled_latin: bool,
    layouts: RefCell<VecDeque<Layout>>,
    target: RefCell<Option<Target>>,
}

impl Engine {
    fn new() -> Option<Self> {
        let write: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let two_d = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let fonts = FONT_DIRECTORY
            .get()
            .and_then(|path| private_fonts(&write, path));
        let has = |name| fonts.as_ref().is_some_and(|fonts| has_family(fonts, name));
        let mut system = None;
        let _ = unsafe { write.GetSystemFontCollection(&mut system, false) };
        Some(Self {
            bundled_cjk: has(CJK),
            bundled_latin: has(LATIN),
            write,
            two_d,
            fonts,
            system,
            layouts: RefCell::new(VecDeque::new()),
            target: RefCell::new(None),
        })
    }

    fn family<'a>(
        &self,
        style: Style<'a>,
        east_asian: bool,
    ) -> (&'a str, Option<&IDWriteFontCollection>) {
        // 「自动（中英分开）」和两款随包字体都走同一条路：中文用思源黑体，
        // 英文与数字用 Roboto Condensed。设置里把字体钉成思源黑体时，混排里
        // 的英文不会跟着变成宽字距的汉字字形；随包字体不在时退回系统字体。
        if !bundled_pair(style.family) {
            return (style.family, None);
        }
        if east_asian || !style.latin_split {
            if self.bundled_cjk {
                (CJK, self.fonts.as_ref())
            } else {
                (DEFAULT_FONT_FAMILY, None)
            }
        } else if self.bundled_latin {
            (LATIN, self.fonts.as_ref())
        } else {
            ("Segoe UI", None)
        }
    }

    fn layout(
        &self,
        text: &[u16],
        bounds: [i32; 2],
        style: Style<'_>,
        flags: u32,
        trim: bool,
    ) -> Option<IDWriteTextLayout> {
        let mut cache = self.layouts.borrow_mut();
        if let Some(index) = cache
            .iter()
            .rposition(|entry| entry.matches(text, bounds, style, flags, trim))
        {
            let entry = cache.remove(index)?;
            let layout = entry.layout.clone();
            cache.push_back(entry);
            return Some(layout);
        }
        let east_asian = has_east_asian_text(text);
        let (family, collection) = self.family(style, east_asian);
        let family_name = wide(family);
        let weight = if style.bold {
            if collection.is_some() {
                DWRITE_FONT_WEIGHT_MEDIUM
            } else {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            }
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let slant = if style.italic && !east_asian {
            DWRITE_FONT_STYLE_ITALIC
        } else {
            DWRITE_FONT_STYLE_NORMAL
        };
        let layout = unsafe {
            let format = self
                .write
                .CreateTextFormat(
                    PCWSTR(family_name.as_ptr()),
                    collection,
                    weight,
                    slant,
                    DWRITE_FONT_STRETCH_NORMAL,
                    style.size.max(1) as f32,
                    w!(""),
                )
                .ok()?;
            format
                .SetWordWrapping(if flags & WRAP != 0 && flags & SINGLE == 0 {
                    DWRITE_WORD_WRAPPING_WRAP
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                })
                .ok()?;
            format
                .SetTextAlignment(if flags & RIGHT != 0 {
                    DWRITE_TEXT_ALIGNMENT_TRAILING
                } else if flags & CENTER != 0 {
                    DWRITE_TEXT_ALIGNMENT_CENTER
                } else {
                    DWRITE_TEXT_ALIGNMENT_LEADING
                })
                .ok()?;
            if flags & MIDDLE != 0 {
                format
                    .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
                    .ok()?;
            }
            if trim {
                let sign = self.write.CreateEllipsisTrimmingSign(&format).ok()?;
                let options = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                format.SetTrimming(&options, &sign).ok()?;
            }
            let layout = self
                .write
                .CreateTextLayout(
                    text,
                    &format,
                    bounds[0].max(1) as f32,
                    bounds[1].max(1) as f32,
                )
                .ok()?;
            if bundled_pair(style.family) && east_asian && style.latin_split {
                let (english, collection) = self.family(style, false);
                let english = wide(english);
                for range in latin_runs(text) {
                    if let Some(collection) = collection.or(self.system.as_ref()) {
                        layout.SetFontCollection(collection, range).ok()?;
                    }
                    layout
                        .SetFontFamilyName(PCWSTR(english.as_ptr()), range)
                        .ok()?;
                    if style.italic {
                        layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range).ok()?;
                    }
                }
            }
            if style.spacing != 0 {
                let spacing = layout.cast::<IDWriteTextLayout1>().ok()?;
                spacing
                    .SetCharacterSpacing(
                        0.0,
                        style.spacing as f32,
                        0.0,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: text.len() as u32,
                        },
                    )
                    .ok()?;
            }
            layout
        };
        if cache.len() >= 256 {
            cache.pop_front();
        }
        cache.push_back(Layout {
            text: text.to_vec(),
            family: style.family.into(),
            size: style.size,
            bold: style.bold,
            italic: style.italic,
            spacing: style.spacing,
            latin_split: style.latin_split,
            bounds,
            flags,
            trim,
            layout: layout.clone(),
        });
        Some(layout)
    }

    pub(super) fn gpu_layout(
        &self,
        text: &[u16],
        bounds: [i32; 2],
        style: Style<'_>,
        flags: u32,
        trim: bool,
    ) -> Option<IDWriteTextLayout> {
        // GPU 路径与现有遮罩路径共用同一份布局缓存、私有字体集合、字重/字间距规则。
        self.layout(text, bounds, style, flags, trim)
    }

    pub(super) fn write_factory(&self) -> &IDWriteFactory {
        &self.write
    }

    pub(super) fn measure(
        &self,
        text: &[u16],
        width: i32,
        style: Style<'_>,
        flags: u32,
    ) -> Option<i32> {
        let layout = self.layout(text, [width, 16_384], style, flags & !MIDDLE, false)?;
        metrics(&layout).map(|metrics| metrics.height.ceil() as i32)
    }

    /// 文本在给定宽度下的真实行数与平均行高。
    ///
    /// 与 `Engine::mask` 返回的行高口径一致（总高除以行数后四舍五入），
    /// GDI 与 GPU 两条渲染路径都拿这一份数字来分带，避免两边行高口径不一致。
    pub(super) fn line_metrics(
        &self,
        text: &[u16],
        width: i32,
        style: Style<'_>,
        flags: u32,
    ) -> Option<(i32, i32)> {
        let layout = self.layout(text, [width.max(1), 16_384], style, flags & !MIDDLE, false)?;
        rows_of(&layout)
    }

    /// 文本在给定宽度下每一行的边界（行尾处的 UTF-16 下标）。
    ///
    /// 用来按可见行数截断文本：切在行边界上，不会把半个字切掉。
    /// `GetLineMetrics` 需要 Windows 10 1703 以上，取不到时返回 `None`，
    /// 由调用方退回到按字符宽度贪心分行。
    pub(super) fn line_spans(
        &self,
        text: &[u16],
        width: i32,
        style: Style<'_>,
        flags: u32,
    ) -> Option<Vec<LineSpan>> {
        let layout = self.layout(text, [width.max(1), 16_384], style, flags & !MIDDLE, false)?;
        let metrics = metrics(&layout)?;
        let count = metrics.lineCount.max(1) as usize;
        let mut buffer = vec![DWRITE_LINE_METRICS::default(); count];
        let mut actual = 0u32;
        unsafe { layout.GetLineMetrics(Some(&mut buffer), &mut actual) }.ok()?;
        let mut spans = Vec::with_capacity(count);
        let mut start = 0usize;
        for line in buffer.iter().take(actual as usize) {
            let end = (start + line.length as usize).min(text.len());
            spans.push(LineSpan { start, end });
            start = end.saturating_add(line.newlineLength as usize);
        }
        // 行边界必须能覆盖整段文本，否则说明这一版 DirectWrite 的口径和预期
        // 不一样，交给调用方走兜底路径。
        (start >= text.len() && !spans.is_empty()).then_some(spans)
    }

    pub(super) fn width(&self, text: &[u16], style: Style<'_>) -> Option<i32> {
        let layout = self.layout(text, [32_768, 16_384], style, SINGLE, false)?;
        metrics(&layout).map(|metrics| metrics.widthIncludingTrailingWhitespace.ceil() as i32)
    }

    pub(super) fn fit(&self, text: &[u16], width: i32, style: Style<'_>) -> Option<usize> {
        let layout = self.layout(text, [32_768, 16_384], style, SINGLE, false)?;
        let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); text.len()];
        let mut count = 0;
        unsafe { layout.GetClusterMetrics(Some(&mut clusters), &mut count) }.ok()?;
        let mut advance = 0.0;
        let mut units = 0;
        for cluster in clusters.iter().take(count as usize) {
            advance += cluster.width;
            if advance > width as f32 {
                break;
            }
            units += usize::from(cluster.length);
        }
        Some(units)
    }

    /// 栅格化字形遮罩，同时返回每行字形簇边界（相对布局原点的 x）。
    ///
    /// 逐字进度用它把切点吸附到字形边界；拿不到行/簇度量时边界为空，
    /// 调用方退回线性切点。
    pub(super) fn mask_with_edges(
        &self,
        dc: isize,
        dirty: [i32; 4],
        bounds: [i32; 4],
        text: &[u16],
        style: Style<'_>,
        flags: u32,
    ) -> Option<(i32, i32, Vec<Vec<f32>>)> {
        let layout = self.layout(
            text,
            [bounds[2] - bounds[0], bounds[3] - bounds[1]],
            style,
            flags,
            true,
        )?;
        let mut paint = self.target.borrow_mut();
        if paint.is_none() {
            *paint = self.make_target();
        }
        let target = paint.as_ref()?;
        let [left, top, right, bottom] = dirty;
        let rect = RECT {
            left,
            top,
            right,
            bottom,
        };
        let drawn = unsafe {
            if target.dc.BindDC(HDC(dc as *mut _), &rect).is_err() {
                return None;
            }
            target.dc.BeginDraw();
            target.dc.Clear(None);
            target.dc.DrawTextLayout(
                D2D_POINT_2F {
                    x: (bounds[0] - left) as f32,
                    y: (bounds[1] - top) as f32,
                },
                &layout,
                &target.white,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
            target.dc.EndDraw(None, None)
        };
        if drawn.is_err() {
            *paint = None;
            return None;
        }
        let edges = line_cluster_edges(&layout, text.len()).unwrap_or_default();
        rows_of(&layout).map(|(height, lines)| (height, lines, edges))
    }

    fn make_target(&self) -> Option<Target> {
        unsafe {
            let dc = self
                .two_d
                .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                })
                .ok()?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let white = dc
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    },
                    None,
                )
                .ok()?;
            Some(Target { dc, white })
        }
    }
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(Some(0)).collect()
}

fn metrics(layout: &IDWriteTextLayout) -> Option<DWRITE_TEXT_METRICS> {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut metrics) }.ok()?;
    Some(metrics)
}

/// 排版结果的行数与平均行高。
///
/// 行高口径：总高除以行数后四舍五入，至少 1。GDI 与 GPU 两条渲染路径都用这一份
/// 数字分带，保证逐字进度的切分位置一致。
fn rows_of(layout: &IDWriteTextLayout) -> Option<(i32, i32)> {
    let metrics = metrics(layout)?;
    let count = metrics.lineCount.max(1);
    let height = (metrics.height / count as f32).round().max(1.0) as i32;
    Some((height, count as i32))
}

/// 排版结果的行数与平均行高（GPU 路径分带用）。
///
/// 行高口径与 `Engine::mask` 返回的一致：总高除以行数后四舍五入，至少 1。
pub(super) fn layout_rows(layout: &IDWriteTextLayout) -> Option<(i32, i32)> {
    rows_of(layout)
}

/// 每行字形簇边界：按行给出递增的 x 坐标列表（相对布局左上角，单位 DIP=像素）。
///
/// 每个元素依次是该行各字形簇的左边界，最后补上该行最后一个簇的右边界；
/// 居中/靠右对齐与换行偏移都由 DirectWrite 的命中测试给出，调用方只需再加上
/// 布局原点 `bounds[0]` 就是绝对坐标。取不到行边界或文本长度对不上时返回 `None`。
pub(super) fn line_cluster_edges(
    layout: &IDWriteTextLayout,
    text_len: usize,
) -> Option<Vec<Vec<f32>>> {
    let metrics = metrics(layout)?;
    let count = metrics.lineCount.max(1) as usize;
    let mut buffer = vec![DWRITE_LINE_METRICS::default(); count];
    let mut actual = 0u32;
    unsafe { layout.GetLineMetrics(Some(&mut buffer), &mut actual) }.ok()?;
    let actual = (actual as usize).min(count);
    if actual == 0 {
        return None;
    }
    let mut spans = Vec::with_capacity(actual);
    let mut start = 0usize;
    for line in buffer.iter().take(actual) {
        let end = (start + line.length as usize).min(text_len);
        spans.push((start, end));
        start = end.saturating_add(line.newlineLength as usize);
    }
    if start < text_len {
        return None;
    }
    let mut rows = Vec::with_capacity(actual);
    for (start, end) in spans {
        let mut edges: Vec<f32> = Vec::new();
        let mut last_right = 0.0f32;
        let mut any = false;
        let mut position = start as u32;
        let end = end as u32;
        while position < end {
            let mut x = 0.0f32;
            let mut y = 0.0f32;
            let mut hit = DWRITE_HIT_TEST_METRICS::default();
            if unsafe { layout.HitTestTextPosition(position, BOOL(0), &mut x, &mut y, &mut hit) }
                .is_err()
            {
                break;
            }
            if hit.length == 0 {
                position += 1;
                continue;
            }
            let left = hit.left;
            let right = hit.left + hit.width;
            if edges.last().is_none_or(|&last| (left - last).abs() > 0.01) {
                edges.push(left);
            }
            any = true;
            last_right = right;
            position += hit.length.max(1);
        }
        if any
            && edges
                .last()
                .is_none_or(|&last| (last_right - last).abs() > 0.01)
        {
            edges.push(last_right);
        }
        rows.push(if any { edges } else { Vec::new() });
    }
    Some(rows)
}

fn private_fonts(write: &IDWriteFactory, directory: &Path) -> Option<IDWriteFontCollection> {
    let factory = write.cast::<IDWriteFactory5>().ok()?;
    unsafe {
        let builder = factory.CreateFontSetBuilder().ok()?;
        for file in FONT_FILES {
            let path: Vec<_> = directory
                .join(file)
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            if let Ok(font) = write.CreateFontFileReference(PCWSTR(path.as_ptr()), None) {
                let _ = builder.AddFontFile(&font);
            }
        }
        let set = builder.CreateFontSet().ok()?;
        if set.GetFontCount() == 0 {
            return None;
        }
        factory
            .CreateFontCollectionFromFontSet(&set)
            .ok()?
            .cast()
            .ok()
    }
}

fn has_family(fonts: &IDWriteFontCollection, name: &str) -> bool {
    let name = wide(name);
    let (mut index, mut exists) = (0, BOOL(0));
    unsafe {
        fonts
            .FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists)
            .is_ok()
            && exists.as_bool()
    }
}

pub(super) const SYMBOL_FAMILY: &str = SYMBOL;
