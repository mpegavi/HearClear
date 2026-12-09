//! Reusable premultiplied BGRA surface for the click-through HUD.

use crate::{Result, DEFAULT_FONT_FAMILY};
use std::{collections::HashMap, ffi::c_void, mem::size_of, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA},
};

pub const CENTER: u32 = DT_CENTER;
pub const LEFT: u32 = DT_LEFT;
pub const SINGLE: u32 = DT_SINGLELINE;
pub const WRAP: u32 = DT_WORDBREAK;
const TEXT_FLAGS: u32 = DT_NOPREFIX | DT_END_ELLIPSIS;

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

pub struct Surface {
    width: i32,
    height: i32,
    canvas: Bitmap,
    mask: Bitmap,
    fonts: HashMap<(i32, bool), HFONT>,
    font_family: String,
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
            font_family: DEFAULT_FONT_FAMILY.into(),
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

    fn clear_fonts(&mut self) {
        for (_, font) in self.fonts.drain().filter(|&(_, font)| font != 0) {
            unsafe { DeleteObject(font) };
        }
    }

    fn font(&mut self, size: i32, bold: bool) -> HFONT {
        let family = &self.font_family;
        *self.fonts.entry((size, bold)).or_insert_with(|| unsafe {
            let family: Vec<_> = family.encode_utf16().chain(Some(0)).collect();
            CreateFontW(
                -size,
                0,
                0,
                0,
                if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32,
                0,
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
        let dc = self.mask.dc;
        let font = self.font(size, bold);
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

    pub fn text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 3],
    ) {
        if text.is_empty() || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let radius = (size / 16).clamp(1, 3);
        let left = (bounds[0] - radius).max(0);
        let top = (bounds[1] - radius).max(0);
        let right = (bounds[2] + radius).min(self.width);
        let bottom = (bounds[3] + radius).min(self.height);
        if left >= right || top >= bottom {
            return;
        }
        let dc = self.mask.dc;
        let font = self.font(size, bold);
        let old = unsafe { SelectObject(dc, font) };
        let clear = rect([left, top, right, bottom]);
        let mut target = rect(bounds);
        unsafe {
            FillRect(dc, &clear, GetStockObject(BLACK_BRUSH));
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut target,
                flags | TEXT_FLAGS,
            );
            if old != 0 {
                SelectObject(dc, old);
            }
        }
        let source = self.mask.pixels();
        let pixels = self.canvas.pixels_mut();
        let [b, g, r] = color;
        let canvas_width = self.width as usize;
        let sample = |x: i32, y: i32| -> u8 {
            if x < left || y < top || x >= right || y >= bottom {
                return 0;
            }
            source[y as usize * canvas_width + x as usize][0]
        };
        for y in top..bottom {
            for x in left..right {
                let fill = sample(x, y);
                let ring = fill
                    .max(sample(x - radius, y))
                    .max(sample(x + radius, y))
                    .max(sample(x, y - radius))
                    .max(sample(x, y + radius))
                    .max(sample(x - 1, y - 1))
                    .max(sample(x + 1, y - 1))
                    .max(sample(x - 1, y + 1))
                    .max(sample(x + 1, y + 1));
                if ring == 0 {
                    continue;
                }
                let shade = (u16::from(ring - fill) * 9 / 255) as u8;
                let ink = [b, g, r].map(|c| premultiply(c, fill) + shade);
                let off = y as usize * canvas_width + x as usize;
                blend(&mut pixels[off], [ink[0], ink[1], ink[2], ring]);
            }
        }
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
