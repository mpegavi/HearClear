//! Reusable premultiplied BGRA surface for the click-through HUD.

use super::font_render;
use crate::{Result, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY};
use std::{collections::HashMap, ffi::c_void, mem::size_of, ptr::null_mut, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA},
};

pub const CENTER: u32 = DT_CENTER;
pub const LEFT: u32 = DT_LEFT;
pub const RIGHT: u32 = DT_RIGHT;
pub const SINGLE: u32 = DT_SINGLELINE;
pub const WRAP: u32 = DT_WORDBREAK;
pub const MIDDLE: u32 = DT_VCENTER;
const TEXT_FLAGS: u32 = DT_NOPREFIX | DT_END_ELLIPSIS;

#[derive(Clone, Copy)]
pub enum Glyph {
    Radio,
    Person,
    Headset,
    Air,
    Pin,
    Car,
    Shield,
}

impl Glyph {
    fn strokes(self) -> &'static [[f32; 5]] {
        match self {
            Self::Radio => &[
                [4., 5., 12., 5., 0.8],
                [4., 5., 4., 13., 0.8],
                [4., 13., 12., 13., 0.8],
                [12., 13., 12., 5., 0.8],
                [5., 5., 5., 2., 0.8],
                [7., 8., 10., 8., 0.7],
                [7., 10., 10., 10., 0.7],
            ],
            Self::Person => &[
                [7., 3., 9., 3., 1.2],
                [9., 3., 10., 5., 1.2],
                [10., 5., 9., 7., 1.2],
                [9., 7., 7., 7., 1.2],
                [7., 7., 6., 5., 1.2],
                [6., 5., 7., 3., 1.2],
                [3., 13., 4., 10., 0.9],
                [4., 10., 12., 10., 0.9],
                [12., 10., 13., 13., 0.9],
            ],
            Self::Headset => &[
                [3., 11., 3., 6., 1.],
                [3., 6., 5., 3., 0.8],
                [5., 3., 11., 3., 0.8],
                [11., 3., 13., 6., 0.8],
                [13., 6., 13., 11., 1.],
                [13., 11., 10., 13., 0.8],
                [10., 13., 8., 13., 0.8],
            ],
            Self::Air => &[
                [2., 5., 14., 5., 0.9],
                [8., 3., 8., 12., 0.9],
                [4., 13., 8., 11., 0.9],
                [8., 11., 12., 13., 0.9],
            ],
            Self::Pin => &[
                [5., 4., 11., 4., 0.8],
                [5., 4., 4., 8., 0.8],
                [11., 4., 12., 8., 0.8],
                [4., 8., 8., 13., 0.8],
                [12., 8., 8., 13., 0.8],
                [8., 6., 8.1, 6., 1.],
            ],
            Self::Car => &[
                [3., 9., 5., 5., 0.8],
                [5., 5., 11., 5., 0.8],
                [11., 5., 13., 9., 0.8],
                [3., 9., 13., 9., 0.8],
                [3., 9., 3., 12., 1.],
                [13., 9., 13., 12., 1.],
                [3., 11., 13., 11., 0.8],
            ],
            Self::Shield => &[
                [8., 2., 13., 4., 0.8],
                [13., 4., 12., 10., 0.8],
                [12., 10., 8., 14., 0.8],
                [8., 14., 4., 10., 0.8],
                [4., 10., 3., 4., 0.8],
                [3., 4., 8., 2., 0.8],
            ],
        }
    }
}

struct Bitmap {
    dc: HDC,
    handle: HBITMAP,
    previous: HGDIOBJ,
    data: *mut [u8; 4],
    pixels: usize,
}

impl Bitmap {
    fn new(width: i32, height: i32) -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(0) };
        if dc == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut data: *mut c_void = null_mut();
        let handle = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut data, 0, 0) };
        if handle == 0 || data.is_null() {
            let error = std::io::Error::last_os_error();
            unsafe { DeleteDC(dc) };
            return Err(error.into());
        }
        let previous = unsafe { SelectObject(dc, handle) };
        if previous == 0 || previous == -1 {
            let error = std::io::Error::last_os_error();
            unsafe {
                DeleteObject(handle);
                DeleteDC(dc);
            }
            return Err(error.into());
        }
        Ok(Self {
            dc,
            handle,
            previous,
            data: data.cast(),
            pixels: width as usize * height as usize,
        })
    }

    fn pixels(&self) -> &[[u8; 4]] {
        // Flush the OS's writes before callers borrow the bitmap's backing memory.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.data, self.pixels)
        }
    }

    fn pixels_mut(&mut self) -> &mut [[u8; 4]] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.data, self.pixels)
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.handle);
            DeleteDC(self.dc);
        }
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum FontFace {
    Subtitle,
    Symbol,
}

pub struct Surface {
    width: i32,
    height: i32,
    canvas: Bitmap,
    mask: Bitmap,
    fonts: HashMap<(i32, bool, bool, String), HFONT>,
    font_family: String,
    letter_spacing: i32,
    italic: bool,
    text_engine: Option<Rc<font_render::Engine>>,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Result<Self> {
        let canvas = Bitmap::new(width, height)?;
        let mask = Bitmap::new(width, height)?;
        unsafe {
            SetBkMode(mask.dc, TRANSPARENT as i32);
            SetTextColor(mask.dc, 0x00ffffff);
        }
        Ok(Self {
            width,
            height,
            canvas,
            mask,
            fonts: HashMap::new(),
            font_family: AUTO_FONT_FAMILY.into(),
            letter_spacing: 0,
            italic: false,
            text_engine: font_render::engine(),
        })
    }

    pub fn size(&self) -> [i32; 2] {
        [self.width, self.height]
    }

    pub fn clear(&mut self) {
        self.canvas.pixels_mut().fill([0; 4]);
    }

    pub fn font_family(&self) -> &str {
        &self.font_family
    }

    pub fn set_font_family(&mut self, family: &str) {
        if self.font_family != family {
            self.clear_fonts();
            self.font_family = family.into();
        }
    }

    pub fn set_letter_spacing(&mut self, spacing: i32) {
        self.letter_spacing = spacing;
        unsafe { SetTextCharacterExtra(self.mask.dc, spacing) };
    }

    pub fn with_original<T>(&mut self, render: impl FnOnce(&mut Self) -> T) -> T {
        let previous = std::mem::replace(&mut self.italic, true);
        let result = render(self);
        self.italic = previous;
        result
    }

    fn clear_fonts(&mut self) {
        for (_, font) in self.fonts.drain().filter(|&(_, font)| font != 0) {
            unsafe { DeleteObject(font) };
        }
    }

    fn style(&self, size: i32, bold: bool, face: FontFace) -> font_render::Style<'_> {
        let family = match face {
            FontFace::Subtitle => self.font_family.as_str(),
            FontFace::Symbol => font_render::SYMBOL_FAMILY,
        };
        font_render::Style {
            family,
            size,
            bold,
            italic: self.italic && face == FontFace::Subtitle,
            spacing: if face == FontFace::Subtitle {
                self.letter_spacing
            } else {
                0
            },
        }
    }

    fn fallback_font(&mut self, text: &[u16], size: i32, bold: bool, face: FontFace) -> HFONT {
        let style = self.style(size, bold, face);
        let east_asian = font_render::has_east_asian_text(text);
        let family = if style.family == AUTO_FONT_FAMILY {
            if east_asian {
                DEFAULT_FONT_FAMILY
            } else {
                "Segoe UI"
            }
        } else {
            style.family
        };
        let italic = style.italic && !east_asian;
        *self
            .fonts
            .entry((size, bold, italic, family.into()))
            .or_insert_with_key(|(_, _, _, family)| unsafe {
                let family: Vec<_> = family.encode_utf16().chain(Some(0)).collect();
                CreateFontW(
                    -size,
                    0,
                    0,
                    0,
                    if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32,
                    u32::from(italic),
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    ANTIALIASED_QUALITY as u32,
                    DEFAULT_PITCH as u32,
                    family.as_ptr(),
                )
            })
    }

    pub fn measure(&mut self, text: &[u16], width: i32, size: i32, bold: bool, flags: u32) -> i32 {
        if text.is_empty() || width < 1 {
            return 0;
        }
        if let Some(height) = self.text_engine.as_ref().and_then(|engine| {
            engine.measure(
                text,
                width,
                self.style(size, bold, FontFace::Subtitle),
                flags,
            )
        }) {
            return height;
        }
        let dc = self.mask.dc;
        let font = self.fallback_font(text, size, bold, FontFace::Subtitle);
        let old = unsafe { SelectObject(dc, font) };
        let mut bounds = rect([0, 0, width, 0]);
        let height = unsafe {
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut bounds,
                flags | DT_CALCRECT | DT_NOPREFIX,
            )
        };
        if old != 0 {
            unsafe { SelectObject(dc, old) };
        }
        height
    }

    fn width_in_font(&mut self, text: &[u16], font: HFONT) -> i32 {
        let mut extent = SIZE { cx: 0, cy: 0 };
        let dc = self.mask.dc;
        unsafe {
            let previous = SelectObject(dc, font);
            GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut extent);
            if previous != 0 {
                SelectObject(dc, previous);
            }
        }
        extent.cx
    }

    pub fn text_width(&mut self, text: &[u16], size: i32, bold: bool) -> i32 {
        self.measure_width(text, size, bold, FontFace::Subtitle)
    }

    fn measure_width(&mut self, text: &[u16], size: i32, bold: bool, face: FontFace) -> i32 {
        if text.is_empty() {
            return 0;
        }
        if let Some(width) = self
            .text_engine
            .as_ref()
            .and_then(|engine| engine.width(text, self.style(size, bold, face)))
        {
            return width;
        }
        let font = self.fallback_font(text, size, bold, face);
        self.width_in_font(text, font)
    }

    fn fitted_units(&mut self, text: &[u16], width: i32, size: i32, bold: bool) -> usize {
        if text.is_empty() || width <= 0 {
            return 0;
        }
        if let Some(units) = self
            .text_engine
            .as_ref()
            .and_then(|engine| engine.fit(text, width, self.style(size, bold, FontFace::Subtitle)))
        {
            return units;
        }
        let dc = self.mask.dc;
        let font = self.fallback_font(text, size, bold, FontFace::Subtitle);
        if unsafe { GetTextCharacterExtra(dc) } != 0 {
            let (mut first, mut last) = (0, text.len());
            while first < last {
                let middle = first + (last - first).div_ceil(2);
                let extra_unit = usize::from(
                    text.get(middle)
                        .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit)),
                );
                if self.width_in_font(&text[..middle + extra_unit], font) <= width {
                    first = middle;
                } else {
                    last = middle - 1;
                }
            }
            return first;
        }
        let mut extent = SIZE { cx: 0, cy: 0 };
        let mut fit = 0;
        unsafe {
            let previous = SelectObject(dc, font);
            GetTextExtentExPointW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                width.max(0),
                &mut fit,
                null_mut(),
                &mut extent,
            );
            if previous != 0 {
                SelectObject(dc, previous);
            }
        }
        (fit.max(0) as usize).min(text.len())
    }

    pub fn text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 4],
    ) {
        self.draw_text(
            text,
            bounds,
            size,
            bold,
            FontFace::Subtitle,
            flags,
            color,
            None,
        );
    }

    pub fn lyric_text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 4],
        progress: Option<u8>,
    ) {
        self.draw_text(
            text,
            bounds,
            size,
            bold,
            FontFace::Subtitle,
            flags,
            color,
            progress,
        );
    }

    pub fn music_note_width(&mut self, size: i32) -> i32 {
        if size < 1 {
            return 0;
        }
        let extra = self.letter_spacing;
        self.set_letter_spacing(0);
        let width = self
            .measure_width(&['♫' as u16], size, false, FontFace::Symbol)
            .max(1);
        self.set_letter_spacing(extra);
        width
    }

    pub fn music_note(&mut self, bounds: [i32; 4], size: i32, color: [u8; 4]) {
        if size < 1 || color[3] == 0 {
            return;
        }
        let extra = self.letter_spacing;
        self.set_letter_spacing(0);
        self.draw_text(
            &['♫' as u16],
            bounds,
            size,
            false,
            FontFace::Symbol,
            CENTER | SINGLE | DT_VCENTER,
            color,
            None,
        );
        self.set_letter_spacing(extra);
    }

    fn draw_text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        face: FontFace,
        flags: u32,
        [b, g, r, opacity]: [u8; 4],
        progress: Option<u8>,
    ) {
        if opacity == 0 || text.is_empty() || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let outline = (size as f32 * 0.052).clamp(0.8, 2.6);
        let radius = outline.ceil() as i32;
        let left = (bounds[0] - radius).max(0);
        let top = (bounds[1] - radius).max(0);
        let right = (bounds[2] + radius).min(self.width);
        let bottom = (bounds[3] + radius).min(self.height);
        if left >= right || top >= bottom {
            return;
        }
        let dc = self.mask.dc;
        let dirty = [left, top, right, bottom];
        let line_height = self
            .text_engine
            .as_ref()
            .and_then(|engine| {
                engine.mask(dc, dirty, bounds, text, self.style(size, bold, face), flags)
            })
            .unwrap_or_else(|| {
                let font = self.fallback_font(text, size, bold, face);
                self.gdi_mask(dc, dirty, bounds, text, font, flags)
            });
        let line_height = if flags & SINGLE != 0 {
            bounds[3] - bounds[1]
        } else {
            line_height
        };
        let lines = ((bounds[3] - bounds[1] + line_height - 1) / line_height).max(1);
        let close = ((outline + 0.5 - 1.414).clamp(0.0, 1.0) * 255.0).round() as u8;
        let edge = ((outline + 0.5 - radius as f32).clamp(0.0, 1.0) * 255.0).round() as u8;
        let near = ((outline - 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
        let source = self.mask.pixels();
        let pixels = self.canvas.pixels_mut();
        let canvas_width = self.width as usize;
        let sample = |x: i32, y: i32| -> u8 {
            if x < left || y < top || x >= right || y >= bottom {
                return 0;
            }
            source[y as usize * canvas_width + x as usize][0]
        };
        for y in top..bottom {
            let cut = progress.map_or(right, |progress| {
                let line = ((y - bounds[1]) / line_height).clamp(0, lines - 1);
                let amount = (i32::from(progress) * lines - line * 100).clamp(0, 100);
                bounds[0] + (bounds[2] - bounds[0]) * amount / 100
            });
            for x in left..right {
                let fill = sample(x, y);
                let mut ring = fill
                    .max(premultiply(sample(x - 1, y), near))
                    .max(premultiply(sample(x + 1, y), near))
                    .max(premultiply(sample(x, y - 1), near))
                    .max(premultiply(sample(x, y + 1), near))
                    .max(premultiply(sample(x - radius, y), edge))
                    .max(premultiply(sample(x + radius, y), edge))
                    .max(premultiply(sample(x, y - radius), edge))
                    .max(premultiply(sample(x, y + radius), edge))
                    .max(premultiply(sample(x - 1, y - 1), close))
                    .max(premultiply(sample(x + 1, y - 1), close))
                    .max(premultiply(sample(x - 1, y + 1), close))
                    .max(premultiply(sample(x + 1, y + 1), close));
                if radius > 2 {
                    ring = ring
                        .max(sample(x - 2, y))
                        .max(sample(x + 2, y))
                        .max(sample(x, y - 2))
                        .max(sample(x, y + 2));
                }
                if ring == 0 {
                    continue;
                }
                let shade = (u16::from(ring - fill) * 9 / 255) as u8;
                let ink = [b, g, r].map(|c| premultiply(c, fill) + shade);
                let off = y as usize * canvas_width + x as usize;
                let opacity = if x < cut {
                    opacity
                } else {
                    premultiply(opacity, 174)
                };
                blend(
                    &mut pixels[off],
                    [
                        premultiply(ink[0], opacity),
                        premultiply(ink[1], opacity),
                        premultiply(ink[2], opacity),
                        premultiply(ring, opacity),
                    ],
                );
            }
        }
    }

    fn gdi_mask(
        &self,
        dc: HDC,
        dirty: [i32; 4],
        bounds: [i32; 4],
        text: &[u16],
        font: HFONT,
        flags: u32,
    ) -> i32 {
        let mut target = rect(bounds);
        let mut metrics: TEXTMETRICW = unsafe { std::mem::zeroed() };
        unsafe {
            let previous = SelectObject(dc, font);
            FillRect(dc, &rect(dirty), GetStockObject(BLACK_BRUSH));
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut target,
                flags | TEXT_FLAGS,
            );
            GetTextMetricsW(dc, &mut metrics);
            if previous != 0 {
                SelectObject(dc, previous);
            }
        }
        metrics.tmHeight.max(1)
    }

    pub fn icon(
        &mut self,
        glyph: Glyph,
        [left, top]: [i32; 2],
        size: i32,
        [b, g, r, opacity]: [u8; 4],
    ) {
        if opacity == 0 || size < 1 {
            return;
        }
        let scale = size as f32 / 16.0;
        let width = self.width as usize;
        let right = (left + size).min(self.width);
        let bottom = (top + size).min(self.height);
        let pixels = self.canvas.pixels_mut();
        for y in top.max(0)..bottom {
            for x in left.max(0)..right {
                let [px, py] = [(x - left) as f32 + 0.5, (y - top) as f32 + 0.5];
                let coverage = glyph
                    .strokes()
                    .iter()
                    .map(|&[ax, ay, bx, by, radius]| {
                        let [ax, ay, dx, dy] =
                            [ax * scale, ay * scale, (bx - ax) * scale, (by - ay) * scale];
                        let t =
                            (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
                        let distance = (px - ax - t * dx).hypot(py - ay - t * dy);
                        (radius * scale + 0.5 - distance).clamp(0., 1.)
                    })
                    .fold(0.0f32, f32::max);
                let a = (f32::from(opacity) * coverage).round() as u8;
                if a != 0 {
                    let dst = &mut pixels[y as usize * width + x as usize];
                    blend(
                        dst,
                        [premultiply(b, a), premultiply(g, a), premultiply(r, a), a],
                    );
                }
            }
        }
    }

    pub fn blit(&self, target: HDC, x: i32, y: i32) {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            AlphaBlend(
                target,
                x,
                y,
                self.width,
                self.height,
                self.canvas.dc,
                0,
                0,
                self.width,
                self.height,
                blend,
            )
        };
    }

    pub fn fill(&mut self, [left, top, right, bottom]: [i32; 4], [b, g, r, a]: [u8; 4]) {
        let width = self.width as usize;
        let left = left.clamp(0, self.width) as usize;
        let right = right.clamp(left as i32, self.width) as usize;
        let bottom = bottom.clamp(0, self.height) as usize;
        let pixels = self.canvas.pixels_mut();
        let color = [premultiply(b, a), premultiply(g, a), premultiply(r, a), a];
        for y in top.max(0) as usize..bottom {
            for dst in &mut pixels[y * width + left..y * width + right] {
                blend(dst, color);
            }
        }
    }

    pub fn present(&self, hwnd: HWND, x: i32, y: i32) -> bool {
        let where_to = POINT { x, y };
        let size = SIZE {
            cx: self.width,
            cy: self.height,
        };
        let origin = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                0,
                &where_to,
                &size,
                self.canvas.dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_text_produces_a_grayscale_mask_and_respects_character_spacing() -> Result<()> {
        font_render::initialize_hud_fonts(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
        let mut surface = Surface::new(280, 56)?;
        let words: Vec<_> = "路人 ABC：前方有车".encode_utf16().collect();
        let engine = surface
            .text_engine
            .clone()
            .ok_or("DirectWrite did not initialize")?;
        let normal = engine
            .width(&words, surface.style(22, false, FontFace::Subtitle))
            .ok_or("Could not measure a mixed line")?;
        surface.set_letter_spacing(3);
        let style = surface.style(22, false, FontFace::Subtitle);
        assert!(engine.width(&words, style).unwrap() > normal);
        assert!(engine.fit(&words, normal / 2, style).unwrap() < words.len());
        let rect = [0, 0, 280, 56];
        assert!(engine
            .mask(surface.mask.dc, rect, rect, &words, style, LEFT | SINGLE)
            .is_some());
        let pixels = surface.mask.pixels();
        assert!(pixels.iter().any(|pixel| pixel[0] > 200));
        assert!(pixels.iter().any(|pixel| (1..=199).contains(&pixel[0])));
        assert!(pixels
            .iter()
            .all(|pixel| pixel[0] == pixel[1] && pixel[1] == pixel[2]));
        Ok(())
    }
}

/// A centered line with a separately styled leading label or music glyph.
pub struct InlineLine {
    pub first_end: usize,
    pub rest_start: usize,
    lead_width: i32,
    text_width: i32,
    gap: i32,
    first_height: i32,
    height: i32,
}

impl InlineLine {
    pub fn measure(
        surface: &mut Surface,
        text: &[u16],
        width: i32,
        font: i32,
        bold: bool,
        [lead_width, lead_height]: [i32; 2],
        gap: i32,
    ) -> Self {
        let newline = text
            .iter()
            .position(|&unit| unit == 10 || unit == 13)
            .unwrap_or(text.len());
        let fit = surface.fitted_units(&text[..newline], width - lead_width - gap, font, bold);
        let mut end = fit;
        if end > 0
            && text
                .get(end)
                .is_some_and(|&unit| (0xdc00..=0xdfff).contains(&unit))
        {
            end -= 1;
        }
        let ascii_word =
            |unit: u16| u8::try_from(unit).is_ok_and(|unit| unit.is_ascii_alphanumeric());
        if end > 0 && end < newline && ascii_word(text[end - 1]) && ascii_word(text[end]) {
            if let Some(space) = text[..end].iter().rposition(|&unit| unit == 32) {
                if space > 0 {
                    end = space;
                }
            }
        }
        let mut rest_start = end;
        while text
            .get(rest_start)
            .is_some_and(|&unit| matches!(unit, 9 | 10 | 13 | 32))
        {
            rest_start += 1;
        }
        while end > 0 && matches!(text[end - 1], 9 | 32) {
            end -= 1;
        }
        let first = &text[..end];
        let text_width = surface.text_width(first, font, bold);
        let first_height = surface
            .measure(first, width, font, bold, SINGLE)
            .max(lead_height);
        let height =
            first_height + surface.measure(&text[rest_start..], width, font, bold, CENTER | WRAP);
        Self {
            first_end: end,
            rest_start,
            lead_width,
            text_width,
            gap,
            first_height,
            height,
        }
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn bounds(&self, [left, top, right, bottom]: [i32; 4]) -> [[i32; 4]; 3] {
        let width = self.lead_width + self.gap + self.text_width;
        let start = left + ((right - left - width) / 2).max(0);
        let split = (top + self.first_height).min(bottom);
        [
            [start, top, (start + self.lead_width).min(right), split],
            [
                (start + self.lead_width + self.gap).min(right),
                top,
                (start + width).min(right),
                split,
            ],
            [left, split, right, bottom],
        ]
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.clear_fonts();
    }
}

fn rect([left, top, right, bottom]: [i32; 4]) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn premultiply(value: u8, alpha: u8) -> u8 {
    (u16::from(value) * u16::from(alpha) / 255) as u8
}

fn blend(dst: &mut [u8; 4], src: [u8; 4]) {
    let inverse = 255 - src[3];
    for (dst, src) in dst.iter_mut().zip(src) {
        *dst = src.saturating_add(premultiply(*dst, inverse));
    }
}
