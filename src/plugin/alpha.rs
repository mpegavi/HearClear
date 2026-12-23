//! Reusable premultiplied BGRA surface for the click-through HUD.

use super::font_render;
use crate::{lyric_layout::InkInset, Result, AUTO_FONT_FAMILY, DEFAULT_FONT_FAMILY};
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

/// 文本在给定宽度下的分行结果：真实行数、平均行高、每行行尾处的 UTF-16 下标。
pub struct TextRows {
    /// 真实行数（至少 1）。
    pub count: i32,
    /// 平均行高（像素，至少 1）。
    pub row_height: i32,
    /// 每行行尾处的 UTF-16 下标，长度与行数一致。
    pub ends: Vec<usize>,
}

struct Bitmap {
    dc: HDC,
    handle: HBITMAP,
    previous: HGDIOBJ,
    data: *mut [u8; 4],
    width: i32,
    height: i32,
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
            width,
            height,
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

struct WidthEntry {
    text: Vec<u16>,
    size: i32,
    bold: bool,
    spacing: i32,
    latin_split: bool,
    italic: bool,
    width: i32,
}

/// 排版缓存容量上限（宽度 / 测量高度 / 省略边界各一份）。
const LAYOUT_CACHE_LIMIT: usize = 2048;
/// `layout_key` 里区分调用类别的标签，避免测量高度与省略边界共用同一个键。
const MEASURE_TAG: u64 = 1;
const FIT_TAG: u64 = 2;

/// 多行排版 / 断行高度：上游引擎每帧对同一段文字反复问 `measure`（换行后的
/// 行高、原文行高、行数），DirectWrite 的布局缓存只省掉建布局，取度量与
/// GDI `DrawTextW(DT_CALCRECT)` 的回退路径仍要每次真算。
struct MeasureEntry {
    text: Vec<u16>,
    width: i32,
    size: i32,
    bold: bool,
    flags: u32,
    spacing: i32,
    latin_split: bool,
    italic: bool,
    value: i32,
}

impl MeasureEntry {
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        text: &[u16],
        width: i32,
        size: i32,
        bold: bool,
        flags: u32,
        spacing: i32,
        latin_split: bool,
        italic: bool,
    ) -> bool {
        self.width == width
            && self.size == size
            && self.bold == bold
            && self.flags == flags
            && self.spacing == spacing
            && self.latin_split == latin_split
            && self.italic == italic
            && self.text.as_slice() == text
    }
}

/// 省略边界（`GetTextExtentExPointW` / DirectWrite 聚类宽度）：上游字幕条
/// 滚动与分页每帧都要问一遍「这段文字在给定宽度里放得下几个字符」。
struct FitEntry {
    text: Vec<u16>,
    width: i32,
    size: i32,
    bold: bool,
    spacing: i32,
    latin_split: bool,
    italic: bool,
    value: usize,
}

impl FitEntry {
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        text: &[u16],
        width: i32,
        size: i32,
        bold: bool,
        spacing: i32,
        latin_split: bool,
        italic: bool,
    ) -> bool {
        self.width == width
            && self.size == size
            && self.bold == bold
            && self.spacing == spacing
            && self.latin_split == latin_split
            && self.italic == italic
            && self.text.as_slice() == text
    }
}

/// 上一段画进遮罩位图的文字。警频字幕条每个字带 16 层阴影（8 个角度 × 2 个
/// 半径），它们只有位置和颜色不同、字形完全一样；记住上一次的字形遮罩后，
/// 后面 16 次只需要按整数偏移读取覆盖度重新上色，不必重复排字和栅格化。
struct TextMaskCache {
    text: Vec<u16>,
    size: i32,
    bold: bool,
    face: FontFace,
    flags: u32,
    width: i32,
    height: i32,
    /// 渲染时的原始左上角（含对齐前传入的 bounds 原点）。
    anchor: [i32; 2],
    /// 实际画进遮罩且未被裁剪的区域。
    dirty: [i32; 4],
}

impl TextMaskCache {
    fn matches(
        &self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        face: FontFace,
        flags: u32,
    ) -> bool {
        self.size == size
            && self.bold == bold
            && self.face == face
            && self.flags == flags
            && self.width == bounds[2] - bounds[0]
            && self.height == bounds[3] - bounds[1]
            && self.text.as_slice() == text
    }
}

/// 烘焙后的软阴影缓存键：文字、字形参数、画布矩形、阴影覆盖区、每层偏移与
/// 不透明度、正文/阴影颜色。任一项变化都要重新烘焙，保证缩放/字间距/主题
/// 切换后不会复用旧图。字体族切换走 `clear_fonts` 一并清空。
#[derive(PartialEq)]
struct ShadowKey {
    text: Vec<u16>,
    size: i32,
    bold: bool,
    flags: u32,
    bounds: [i32; 4],
    region: [i32; 4],
    spacing: i32,
    latin_split: bool,
    italic: bool,
    taps: Vec<(i32, i32, u8)>,
    alpha: u8,
    shadow: [u8; 3],
}

pub struct Surface {
    /// 位图的实际容量（只增不减）。
    width: i32,
    height: i32,
    /// 本帧真正使用（并提交给窗口）的区域。
    ///
    /// 状态卡的宽度／高度是阻尼动画出来的，每帧差一两个像素。若按帧重建
    /// 位图，就要每帧新建两个设备上下文并重新分配显存——动画期间这一下足以
    /// 让整帧超时。改成「位图只增不减、每帧只用左上角一块」之后，尺寸动画
    /// 只改提交区域，不再碰显存。
    view: [i32; 2],
    canvas: Bitmap,
    mask: Bitmap,
    last_mask: Option<TextMaskCache>,
    /// 烘焙后的软阴影位图（预乘 BGRA，通常为黑色）。键不变时每帧只需一次合成。
    shadow_bitmap: Option<Bitmap>,
    shadow_key: Option<ShadowKey>,
    fonts: HashMap<(i32, bool, bool, String), HFONT>,
    /// 文本宽度记忆化：上游引擎每帧会反复量同一段文字（含逐字符省略），
    /// 避免每次都重新编码 UTF-16 并走 DirectWrite / GDI 测量。
    widths: HashMap<u64, WidthEntry>,
    /// 排版结果缓存：多行度量高度（`measure`）与省略边界（`fitted_units`）。
    /// 键覆盖文本与全部字形参数；字体族变化走 `clear_fonts` 整体清空。
    measures: HashMap<u64, MeasureEntry>,
    fits: HashMap<u64, FitEntry>,
    font_family: String,
    letter_spacing: i32,
    /// 上游状态卡用单一字体（思源黑体），不把拉丁字符换成 Roboto Condensed。
    latin_split: bool,
    italic: bool,
    text_engine: Option<Rc<font_render::Engine>>,
    text_clip: Option<[i32; 2]>,
    clip_rect: Option<[i32; 4]>,
    /// GPU 后端（D3D11 + D2D + DirectComposition 交换链）。`None` 时走上面的 GDI 光栅路径。
    /// DIB 画布在 GPU 模式下也保留（容量同步增长），运行时 GPU 失败可立即切回 GDI 回退。
    gpu: Option<super::gpu::GpuSurface>,
    /// 是否启用 GPU 持久后台位图（逐行脏区重画；只有歌词窗口启用）。
    retained: bool,
    /// 本帧的整帧输出裁剪（面板展开/收起的 reveal 动画）。GDI 画完后用 `clip_to` 清零外部像素；
    /// GPU 路径在绘制前设置，所有绘制自动与此裁剪求交，避免绘制后无法擦除已提交图元。
    output_clip: Option<[i32; 4]>,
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
            view: [width, height],
            canvas,
            mask,
            last_mask: None,
            shadow_bitmap: None,
            shadow_key: None,
            fonts: HashMap::new(),
            widths: HashMap::new(),
            measures: HashMap::new(),
            fits: HashMap::new(),
            font_family: AUTO_FONT_FAMILY.into(),
            letter_spacing: 0,
            latin_split: true,
            italic: false,
            text_engine: font_render::engine(),
            text_clip: None,
            clip_rect: None,
            gpu: None,
            retained: false,
            output_clip: None,
        })
    }

    /// 创建带 GPU 后端的画布：先建好同一套 DIB（测量/回退用），再为 `hwnd` 建交换链与
    /// DirectComposition 视觉树。失败时返回错误，由调用方决定回退 GDI。
    pub fn new_gpu(
        hwnd: HWND,
        width: i32,
        height: i32,
        device: Rc<super::gpu::GpuDevice>,
    ) -> Result<Self> {
        let mut surface = Self::new(width, height)?;
        let gpu = super::gpu::GpuSurface::new(hwnd, width, height, device)
            .map_err(std::io::Error::other)?;
        surface.gpu = Some(gpu);
        Ok(surface)
    }

    pub fn is_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// GPU 后端报告的故障分类：可恢复（设备丢失，走重建）或致命（退 GDI）。
    pub fn gpu_fault(&self) -> Option<crate::present_policy::DeviceFault> {
        self.gpu.as_ref().and_then(|gpu| gpu.fault())
    }

    /// 打开持久后台位图模式：本窗口的绘制先落到持久位图，`present` 时整块复制
    /// 到交换链。这样逐行更新时只需要重画变化的行带（静态行零成本）。
    pub fn enable_retained(&mut self) {
        self.retained = true;
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_retained();
        }
    }

    /// 本帧是否可以只重画一个行带（GPU 持久模式已就绪）。
    pub fn can_partial_band(&self) -> bool {
        self.gpu.as_ref().is_some_and(|gpu| gpu.can_partial_band())
    }

    /// 把本帧的整帧清空改成只清空这个行带（GPU 持久模式）。
    pub fn mark_partial_band(&mut self, band: [i32; 4]) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.mark_partial_band(band);
        }
    }

    /// 丢弃 GPU 后端，保留 DIB 画布与测量缓存，后续按 GDI 路径继续渲染。
    pub fn disable_gpu(&mut self) {
        self.gpu = None;
        self.output_clip = None;
        self.last_mask = None;
        self.shadow_key = None;
    }

    /// 设置本帧 GPU 输出裁剪（GDI 后端不读这个字段，仍走画完后的 `clip_to`）。
    pub fn set_output_clip(&mut self, clip: Option<[i32; 4]>) {
        self.output_clip = clip;
    }

    /// 当前 GPU 整帧输出裁剪（供 `D2DPainter` 的图元绘制取交集）。
    pub(super) fn frame_clip(&self) -> Option<[i32; 4]> {
        self.output_clip
    }

    /// GPU 后端访问器（`D2DPainter` 直接绘制 D2D 图元用）；GDI 模式下返回 `None`。
    pub(super) fn gpu_mut(&mut self) -> Option<&mut super::gpu::GpuSurface> {
        self.gpu.as_mut()
    }

    /// GDI `fill_rect` 的默认裁剪：`clip_rect` 与 `view` 取交，再与 GPU 输出裁剪取交。
    fn effective_view_clip(&self) -> [i32; 4] {
        let base = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        match self.output_clip {
            Some(output) => [
                base[0].max(output[0]),
                base[1].max(output[1]),
                base[2].min(output[2]),
                base[3].min(output[3]),
            ],
            None => base,
        }
    }

    pub fn size(&self) -> [i32; 2] {
        self.view
    }

    /// 位图容量（只增不减的那一块）。
    pub fn capacity(&self) -> [i32; 2] {
        [self.width, self.height]
    }

    /// 调整画布尺寸并保留字体缓存与字体设置。
    ///
    /// 动画期间窗口尺寸逐帧变化时，重建整块 Surface 会丢掉缓存并重新创建两个
    /// 设备上下文；这里只在需要更大空间时才换位图（容量只增不减），尺寸变小
    /// 时只改本帧提交的区域，失败时旧画布保持原样。
    pub fn resize(&mut self, width: i32, height: i32) -> Result<()> {
        if width <= 0 || height <= 0 {
            return Err(std::io::Error::other("画布尺寸必须为正").into());
        }
        if width == self.view[0] && height == self.view[1] {
            return Ok(());
        }
        if width > self.width || height > self.height {
            let canvas_width = width.max(self.width);
            let canvas_height = height.max(self.height);
            let canvas = Bitmap::new(canvas_width, canvas_height)?;
            let mask = Bitmap::new(canvas_width, canvas_height)?;
            unsafe {
                SetBkMode(mask.dc, TRANSPARENT as i32);
                SetTextColor(mask.dc, 0x00ffffff);
                if self.letter_spacing != 0 {
                    SetTextCharacterExtra(mask.dc, self.letter_spacing);
                }
            }
            self.canvas = canvas;
            self.mask = mask;
            self.last_mask = None;
            self.width = canvas_width;
            self.height = canvas_height;
            self.clip_rect = None;
            self.text_clip = None;
            self.output_clip = None;
            if let Some(gpu) = self.gpu.as_mut() {
                // GPU 交换链缓冲与容量同步只增不减；失败只记故障，由上层决定重建或回退 GDI。
                let _ = gpu.resize(canvas_width, canvas_height);
                if self.retained {
                    // 持久后台位图模式在扩容后继续沿用（位图本身按新容量重建）。
                    gpu.set_retained();
                }
            }
        }
        self.view = [width, height];
        Ok(())
    }

    pub fn clear(&mut self) {
        // 每帧重新开始，上一帧的整帧输出裁剪不带入下一帧。
        self.output_clip = None;
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.clear();
            return;
        }
        let (width, height) = (self.view[0] as usize, self.view[1] as usize);
        let stride = self.width as usize;
        let pixels = self.canvas.pixels_mut();
        for row in 0..height.min(self.height as usize) {
            let start = row * stride;
            pixels[start..start + width.min(stride)].fill([0; 4]);
        }
    }

    /// 设置本帧的像素/文字裁剪矩形（上游状态卡的分层裁切用）；`None` 清除。
    pub fn set_clip_rect(&mut self, clip: Option<[i32; 4]>) {
        self.clip_rect = clip;
    }

    /// 直接编辑画布像素（预乘 BGRA），已排除画布外部；裁剪由调用方给出。
    pub fn with_pixels(&mut self, render: impl FnOnce(&mut [[u8; 4]], usize, usize, [i32; 4])) {
        let clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        let pixels = self.canvas.pixels_mut();
        render(pixels, self.width as usize, self.height as usize, clip);
    }

    /// 以直通色 + 覆盖率把单个像素叠加到预乘画布上。
    pub fn blend_straight(&mut self, x: i32, y: i32, [b, g, r]: [u8; 3], alpha: u8) {
        let clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        if alpha == 0
            || x < clip[0].max(0)
            || y < clip[1].max(0)
            || x >= clip[2].min(self.width)
            || y >= clip[3].min(self.height)
        {
            return;
        }
        let width = self.width as usize;
        let pixels = self.canvas.pixels_mut();
        let index = y as usize * width + x as usize;
        blend(
            &mut pixels[index],
            [
                premultiply(b, alpha),
                premultiply(g, alpha),
                premultiply(r, alpha),
                alpha,
            ],
        );
    }

    /// 批量叠加（一次 GdiFlush）：`pixels` 为可编辑画布，`visit` 返回每个要画的像素。
    pub fn for_each_pixel(
        &mut self,
        bounds: [i32; 4],
        mut visit: impl FnMut(i32, i32) -> Option<([u8; 3], u8)>,
    ) {
        let clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        let left = bounds[0].max(clip[0]).max(0);
        let top = bounds[1].max(clip[1]).max(0);
        let right = bounds[2].min(clip[2]).min(self.width);
        let bottom = bounds[3].min(clip[3]).min(self.height);
        if left >= right || top >= bottom {
            return;
        }
        let width = self.width as usize;
        let pixels = self.canvas.pixels_mut();
        for y in top..bottom {
            for x in left..right {
                if let Some(([b, g, r], alpha)) = visit(x, y) {
                    if alpha > 0 {
                        let index = y as usize * width + x as usize;
                        blend(
                            &mut pixels[index],
                            [
                                premultiply(b, alpha),
                                premultiply(g, alpha),
                                premultiply(r, alpha),
                                alpha,
                            ],
                        );
                    }
                }
            }
        }
    }

    /// 纯色填充矩形（预乘混合）。直角背景块、分隔线、遮罩都走这里：
    /// 整块覆盖时按行直接写入，半透明时按行做一次预乘混合，不再逐像素
    /// 走圆角距离函数和回调。
    pub fn fill_rect(&mut self, bounds: [i32; 4], [b, g, r]: [u8; 3], alpha: u8) {
        if alpha == 0 {
            return;
        }
        if self.gpu.is_some() {
            let clip = self.effective_view_clip();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.fill(bounds, [b, g, r, alpha], Some(clip));
            }
            return;
        }
        let clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        let left = bounds[0].max(clip[0]).max(0);
        let top = bounds[1].max(clip[1]).max(0);
        let right = bounds[2].min(clip[2]).min(self.width);
        let bottom = bounds[3].min(clip[3]).min(self.height);
        if left >= right || top >= bottom {
            return;
        }
        let width = self.width as usize;
        let len = (right - left) as usize;
        let pixels = self.canvas.pixels_mut();
        let src = [
            premultiply(b, alpha),
            premultiply(g, alpha),
            premultiply(r, alpha),
            alpha,
        ];
        if alpha == 255 {
            for y in top..bottom {
                let start = y as usize * width + left as usize;
                pixels[start..start + len].fill(src);
            }
            return;
        }
        let inverse = 255 - alpha;
        for y in top..bottom {
            let start = y as usize * width + left as usize;
            for dst in &mut pixels[start..start + len] {
                dst[0] = src[0].saturating_add(premultiply(dst[0], inverse));
                dst[1] = src[1].saturating_add(premultiply(dst[1], inverse));
                dst[2] = src[2].saturating_add(premultiply(dst[2], inverse));
                dst[3] = src[3].saturating_add(premultiply(dst[3], inverse));
            }
        }
    }

    /// 只保留矩形内的像素，其余清零（面板展开/收起时裁出可见区域）。
    ///
    /// 画完之后、`present` 之前调用；像素是预乘 BGRA，清零即全透明。
    pub fn clip_to(&mut self, [left, top, right, bottom]: [i32; 4]) {
        if self.gpu.is_some() {
            // GPU 模式在绘制前通过 `set_output_clip` 应用同一裁剪；这里只更新状态。
            self.output_clip = Some([left, top, right, bottom]);
            return;
        }
        let (width, height) = (self.width as usize, self.height as usize);
        let left = left.clamp(0, self.width) as usize;
        let right = right.clamp(left as i32, self.width) as usize;
        let top = top.clamp(0, self.height) as usize;
        let bottom = bottom.clamp(top as i32, self.height) as usize;
        let pixels = self.canvas.pixels_mut();
        for y in 0..height {
            let row = &mut pixels[y * width..(y + 1) * width];
            if y < top || y >= bottom {
                row.fill([0; 4]);
            } else {
                row[..left].fill([0; 4]);
                row[right..].fill([0; 4]);
            }
        }
    }

    pub fn font_family(&self) -> &str {
        &self.font_family
    }

    pub fn set_font_family(&mut self, family: &str) {
        if self.font_family != family {
            self.clear_fonts();
            self.font_family = family.into();
            self.last_mask = None;
        }
    }

    /// 上游状态卡的字体：所有文字统一用中文字体，仅对普通 HUD 文案做中英分排。
    pub fn set_latin_split(&mut self, enabled: bool) {
        if self.latin_split != enabled {
            self.latin_split = enabled;
            // 字形选择变了，上一段文字缓存下来的遮罩不再适用。
            self.last_mask = None;
        }
    }

    pub fn set_letter_spacing(&mut self, spacing: i32) {
        if self.letter_spacing != spacing {
            self.letter_spacing = spacing;
            self.last_mask = None;
        }
        unsafe { SetTextCharacterExtra(self.mask.dc, spacing) };
    }

    pub fn letter_spacing(&self) -> i32 {
        self.letter_spacing
    }

    pub fn with_original<T>(&mut self, render: impl FnOnce(&mut Self) -> T) -> T {
        let previous = std::mem::replace(&mut self.italic, true);
        self.last_mask = None;
        let result = render(self);
        self.italic = previous;
        self.last_mask = None;
        result
    }

    pub fn with_vertical_text_clip(&mut self, clip: [i32; 2], render: impl FnOnce(&mut Self)) {
        let previous = self.text_clip.replace(clip);
        render(self);
        self.text_clip = previous;
    }

    /// 在 `render` 期间把文字/图元裁剪到给定矩形（与已有裁剪取交），画完恢复。
    /// 切句滑入这类会临时平移绘制矩形的文字用它裁在自己的列里，不压到相邻文字。
    pub fn with_text_clip_rect(&mut self, [left, top, right, bottom]: [i32; 4], render: impl FnOnce(&mut Self)) {
        let previous = self.clip_rect;
        let base = previous.unwrap_or([0, 0, self.view[0], self.view[1]]);
        self.clip_rect = Some([
            base[0].max(left),
            base[1].max(top),
            base[2].min(right),
            base[3].min(bottom),
        ]);
        render(self);
        self.clip_rect = previous;
    }

    fn clear_fonts(&mut self) {
        // 字体族变了：所有以字体为前提的排版缓存一起失效。
        self.widths.clear();
        self.measures.clear();
        self.fits.clear();
        self.shadow_key = None;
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
            latin_split: self.latin_split,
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
        // 与 DirectWrite 那条路一致：自动或随包字体都按中英文分开取。
        let family = if font_render::bundled_pair(style.family) {
            if east_asian || !style.latin_split {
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
        let key = layout_key(
            text.iter().copied(),
            text.len(),
            size,
            bold,
            self.letter_spacing,
            self.latin_split,
            self.italic,
            [MEASURE_TAG, width as u64, u64::from(flags)],
        );
        if let Some(entry) = self.measures.get(&key) {
            if entry.matches(
                text,
                width,
                size,
                bold,
                flags,
                self.letter_spacing,
                self.latin_split,
                self.italic,
            ) {
                return entry.value;
            }
        }
        let value = self.measure_uncached(text, width, size, bold, flags);
        if self.measures.len() >= LAYOUT_CACHE_LIMIT {
            self.measures.clear();
        }
        self.measures.insert(
            key,
            MeasureEntry {
                text: text.to_vec(),
                width,
                size,
                bold,
                flags,
                spacing: self.letter_spacing,
                latin_split: self.latin_split,
                italic: self.italic,
                value,
            },
        );
        value
    }

    fn measure_uncached(
        &mut self,
        text: &[u16],
        width: i32,
        size: i32,
        bold: bool,
        flags: u32,
    ) -> i32 {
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
        if text.is_empty() {
            return 0;
        }
        let key = width_key(
            text.iter().copied(),
            text.len(),
            size,
            bold,
            self.letter_spacing,
            self.latin_split,
            self.italic,
        );
        if let Some(entry) = self.widths.get(&key) {
            if entry.size == size
                && entry.bold == bold
                && entry.spacing == self.letter_spacing
                && entry.latin_split == self.latin_split
                && entry.italic == self.italic
                && entry.text.as_slice() == text
            {
                return entry.width;
            }
        }
        let width = self.measure_width(text, size, bold, FontFace::Subtitle);
        if self.widths.len() >= 1024 {
            self.widths.clear();
        }
        self.widths.insert(
            key,
            WidthEntry {
                text: text.to_vec(),
                size,
                bold,
                spacing: self.letter_spacing,
                latin_split: self.latin_split,
                italic: self.italic,
                width,
            },
        );
        width
    }

    /// 与 `text_width` 相同，但直接从 `&str` 计算哈希，命中时无需分配 UTF-16。
    pub fn text_width_str(&mut self, text: &str, size: i32, bold: bool) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let (spacing, latin_split, italic) = (self.letter_spacing, self.latin_split, self.italic);
        let key = width_key(
            text.encode_utf16(),
            text.encode_utf16().count(),
            size,
            bold,
            spacing,
            latin_split,
            italic,
        );
        if let Some(entry) = self.widths.get(&key) {
            if entry.size == size
                && entry.bold == bold
                && entry.spacing == spacing
                && entry.latin_split == latin_split
                && entry.italic == italic
                && entry.text.iter().copied().eq(text.encode_utf16())
            {
                return entry.width;
            }
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let width = self.measure_width(&units, size, bold, FontFace::Subtitle);
        if self.widths.len() >= 1024 {
            self.widths.clear();
        }
        self.widths.insert(
            key,
            WidthEntry {
                text: units,
                size,
                bold,
                spacing,
                latin_split,
                italic,
                width,
            },
        );
        width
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
        let key = layout_key(
            text.iter().copied(),
            text.len(),
            size,
            bold,
            self.letter_spacing,
            self.latin_split,
            self.italic,
            [FIT_TAG, width as u64, 0],
        );
        if let Some(entry) = self.fits.get(&key) {
            if entry.matches(
                text,
                width,
                size,
                bold,
                self.letter_spacing,
                self.latin_split,
                self.italic,
            ) {
                return entry.value;
            }
        }
        let value = self.fitted_units_uncached(text, width, size, bold);
        if self.fits.len() >= LAYOUT_CACHE_LIMIT {
            self.fits.clear();
        }
        self.fits.insert(
            key,
            FitEntry {
                text: text.to_vec(),
                width,
                size,
                bold,
                spacing: self.letter_spacing,
                latin_split: self.latin_split,
                italic: self.italic,
                value,
            },
        );
        value
    }

    fn fitted_units_uncached(&mut self, text: &[u16], width: i32, size: i32, bold: bool) -> usize {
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

    /// 文本在给定宽度下的分行结果。
    ///
    /// 行数决定逐字进度按几行摊算，行边界决定按可见行数截断文本的位置——
    /// GDI 与 GPU 两条渲染路径共用这一份结果，两边的表现才不会不一致。
    pub fn text_rows(
        &mut self,
        text: &[u16],
        width: i32,
        size: i32,
        bold: bool,
        flags: u32,
    ) -> TextRows {
        if text.is_empty() || width < 1 {
            return TextRows {
                count: 1,
                row_height: size.max(1),
                ends: Vec::new(),
            };
        }
        let engine = self.text_engine.clone();
        let spans = engine.as_ref().and_then(|engine| {
            let style = self.style(size, bold, FontFace::Subtitle);
            engine.line_spans(text, width, style, flags)
        });
        let ends = match spans {
            Some(spans) => spans.into_iter().map(|span| span.end).collect(),
            None => self.greedy_line_ends(text, width, size, bold),
        };
        let metrics = engine.as_ref().and_then(|engine| {
            let style = self.style(size, bold, FontFace::Subtitle);
            engine.line_metrics(text, width, style, flags)
        });
        let (row_height, count) = metrics.unwrap_or((size.max(1), 1));
        TextRows {
            count: count.max(ends.len() as i32).max(1),
            row_height: row_height.max(1),
            ends,
        }
    }

    /// 兜底的分行：DirectWrite 拿不到行边界时，按字符宽度贪心折行。
    ///
    /// 只在没有 DirectWrite（或系统版本太老）时才会走到这里；正常情况下
    /// 走的是排版给出的真实行边界。
    fn greedy_line_ends(&mut self, text: &[u16], width: i32, size: i32, bold: bool) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut start = 0usize;
        while start < text.len() {
            if let Some(offset) = text[start..]
                .iter()
                .position(|&unit| unit == 10 || unit == 13)
            {
                let end = start + offset;
                ends.push(end);
                let mut next = end + 1;
                if text.get(end) == Some(&10) && text.get(next) == Some(&13) {
                    next += 1;
                }
                start = next;
                continue;
            }
            let fit = self.fitted_units(&text[start..], width, size, bold);
            let end = (start + fit).min(text.len());
            if end >= text.len() {
                ends.push(text.len());
                break;
            }
            let end = if end > start { end } else { start + 1 };
            ends.push(end);
            start = end;
        }
        ends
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
            false,
        );
    }

    /// 无描边/阴影的普通文字（上游状态卡用；保留纯色字形）。
    pub fn plain_text(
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
            true,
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
        progress: Option<u16>,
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
            false,
        );
    }

    pub fn music_note_width(&mut self, size: i32, note: char) -> i32 {
        if size < 1 {
            return 0;
        }
        let extra = self.letter_spacing;
        self.set_letter_spacing(0);
        // 音符按 UTF-16 编码（增补平面字符如 🎵 占两个单元），与绘制用同一串。
        let mut encoded = [0u16; 2];
        let units = note.encode_utf16(&mut encoded);
        let width = self
            .measure_width(units, size, false, FontFace::Symbol)
            .max(1);
        self.set_letter_spacing(extra);
        width
    }

    /// 音符字形在它的槽位（宽度 `music_note_width`，居中绘制）里的 ink 内缩。
    ///
    /// 用 DirectWrite overhang 度量算「字形真正画在哪」：槽位是 advance 宽度，
    /// 字形 ink 可能偏左/偏右，前后留白不对称。拿不到度量时返回 `(0, 0)`，
    /// 排版退回原来的 advance 口径。
    pub fn music_note_ink(&mut self, size: i32, note: char) -> InkInset {
        if size < 1 {
            return InkInset::default();
        }
        let width = self.music_note_width(size, note);
        let extra = self.letter_spacing;
        self.set_letter_spacing(0);
        let mut encoded = [0u16; 2];
        let units = note.encode_utf16(&mut encoded);
        let inset = {
            let style = self.style(size, false, FontFace::Symbol);
            let engine = self.text_engine.clone();
            engine
                .as_ref()
                .and_then(|engine| engine.ink_insets(units, width, style, CENTER | SINGLE | MIDDLE))
                .map(|(left, right)| InkInset { left, right })
                .unwrap_or_default()
        };
        self.set_letter_spacing(extra);
        inset
    }

    /// 文本在给定绘制盒宽度里的字形 ink 内缩（像素）。
    ///
    /// `flags` 要与实际绘制时一致（左对齐 / 单行 / 垂直居中）；字体族、字重、
    /// 字间距、斜体都取当前 `Surface` 的设置。拿不到 DirectWrite 度量时返回
    /// `(0, 0)`，排版退回 advance 口径。
    pub fn text_ink(
        &mut self,
        text: &[u16],
        size: i32,
        bold: bool,
        width: i32,
        flags: u32,
    ) -> InkInset {
        if text.is_empty() || size < 1 || width < 1 {
            return InkInset::default();
        }
        let style = self.style(size, bold, FontFace::Subtitle);
        let engine = self.text_engine.clone();
        engine
            .as_ref()
            .and_then(|engine| engine.ink_insets(text, width, style, flags))
            .map(|(left, right)| InkInset { left, right })
            .unwrap_or_default()
    }

    /// 音符与歌词文字之间的间距：取歌词字体里一个空格的宽度（随字号/字重变化）。
    ///
    /// 以前写死为字号/12（默认 27 号字只有 2px），而音符按 `prefix_size`
    /// （字号的 5/3）绘制，音符与文字会贴在一起。`bold` 是歌词文字的字重，
    /// 与 `text_width` 的口径一致。
    pub fn music_note_gap(&mut self, size: i32, bold: bool) -> i32 {
        if size < 1 {
            return 0;
        }
        self.text_width(&[' ' as u16], size, bold).max(1)
    }

    pub fn music_note(&mut self, bounds: [i32; 4], size: i32, color: [u8; 4], note: char) {
        if size < 1 || color[3] == 0 {
            return;
        }
        let extra = self.letter_spacing;
        self.set_letter_spacing(0);
        let mut encoded = [0u16; 2];
        let units = note.encode_utf16(&mut encoded);
        self.draw_text(
            units,
            bounds,
            size,
            false,
            FontFace::Symbol,
            CENTER | SINGLE | DT_VCENTER,
            color,
            None,
            false,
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
        progress: Option<u16>,
        plain: bool,
    ) {
        if self.gpu.is_some() {
            // 字体族/字重/字间距/斜体的取值与 GDI `style()` 完全一致；GPU 后端用同一份
            // DirectWrite 布局（私有字体集合）绘制。
            let family = match face {
                FontFace::Subtitle => self.font_family.clone(),
                FontFace::Symbol => font_render::SYMBOL_FAMILY.to_owned(),
            };
            let request = super::gpu::GpuTextRequest {
                text,
                bounds,
                size,
                bold,
                family: &family,
                italic: self.italic && face == FontFace::Subtitle,
                latin_split: self.latin_split,
                spacing: if face == FontFace::Subtitle {
                    self.letter_spacing
                } else {
                    0
                },
                flags,
                color: [b, g, r, opacity],
                progress,
                plain,
                view: self.view,
                canvas: [self.width, self.height],
                clip: self.clip_rect,
                output_clip: self.output_clip,
                text_clip: self.text_clip,
            };
            let engine = self.text_engine.clone();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.draw_text(&engine, &request);
            }
            return;
        }
        if opacity == 0 || text.is_empty() || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let weights = crate::text_ring::ring_weights(size);
        let radius = if plain { 0 } else { weights.radius };
        let left = (bounds[0] - radius).max(0);
        let [clip_top, clip_bottom] = self.text_clip.unwrap_or([0, self.height]);
        let rect_clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        let left = left.max(rect_clip[0]);
        let top = (bounds[1] - radius).max(0).max(clip_top).max(rect_clip[1]);
        let right = (bounds[2] + radius).min(self.width).min(rect_clip[2]);
        let bottom = (bounds[3] + radius)
            .min(self.height)
            .min(clip_bottom)
            .min(rect_clip[3]);
        if left >= right || top >= bottom {
            return;
        }
        let raw_dirty = [left, top, right, bottom];
        let cacheable = plain && progress.is_none();
        let (sample_rect, shift, rendered) =
            self.prepare_mask(raw_dirty, bounds, text, size, bold, face, flags, cacheable);
        // 行数用排版给出的真实行数：文本被截断成几行，逐字进度就按几行摊算，
        // 不再靠「可用高度 ÷ 行高」反推（反推会把半行也算进去，切点就会落在
        // 别的行上）。
        let (line_height, lines) = match rendered {
            Some((height, count)) if flags & SINGLE == 0 => (height, count),
            _ => (bounds[3] - bounds[1], 1),
        };
        // 逐字切点：按行宽比例线性推进，高亮平滑扫过整行。
        let cuts: Vec<i32> = match progress {
            Some(progress) => (0..lines)
                .map(|line| {
                    crate::lyric_layout::row_cut(bounds[0], bounds[2], progress, lines, line)
                })
                .collect(),
            None => Vec::new(),
        };
        let near = weights.near;
        let edge = weights.edge;
        let close = weights.close;
        let source = self.mask.pixels();
        let pixels = self.canvas.pixels_mut();
        let canvas_width = self.width as usize;
        let sample = |x: i32, y: i32| -> u8 {
            let sx = x - shift[0];
            let sy = y - shift[1];
            if sx < sample_rect[0]
                || sy < sample_rect[1]
                || sx >= sample_rect[2]
                || sy >= sample_rect[3]
            {
                return 0;
            }
            source[sy as usize * canvas_width + sx as usize][0]
        };
        let cut_at = |y: i32| -> i32 {
            if progress.is_none() {
                return right;
            }
            let line = ((y - bounds[1]) / line_height).clamp(0, lines - 1);
            cuts.get(line as usize).copied().unwrap_or(right)
        };
        if plain {
            // 纯色字形（有底板的状态卡/字幕条）：不需要逐像素采样邻域做描边，
            // 直接把遮罩覆盖率乘上颜色叠加，省掉每像素十几次采样。
            for y in top..bottom {
                let cut = cut_at(y);
                for x in left..right {
                    let fill = sample(x, y);
                    if fill == 0 {
                        continue;
                    }
                    let opacity = if x < cut {
                        opacity
                    } else {
                        premultiply(opacity, 174)
                    };
                    let alpha = premultiply(fill, opacity);
                    let off = y as usize * canvas_width + x as usize;
                    blend(
                        &mut pixels[off],
                        [
                            premultiply(b, alpha),
                            premultiply(g, alpha),
                            premultiply(r, alpha),
                            alpha,
                        ],
                    );
                }
            }
            return;
        }
        for y in top..bottom {
            let cut = cut_at(y);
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
                let [ink_b, ink_g, ink_r, alpha] =
                    crate::text_ring::gdi_composite(fill, ring, [b, g, r]);
                let off = y as usize * canvas_width + x as usize;
                let opacity = if x < cut {
                    opacity
                } else {
                    premultiply(opacity, 174)
                };
                blend(
                    &mut pixels[off],
                    [
                        premultiply(ink_b, opacity),
                        premultiply(ink_g, opacity),
                        premultiply(ink_r, opacity),
                        premultiply(alpha, opacity),
                    ],
                );
            }
        }
    }

    /// 准备字形遮罩：命中 `last_mask` 时按整数偏移复用，否则调用 DirectWrite /
    /// GDI 栅格化并刷新缓存。返回（可采样区域，相对锚点的平移，新栅格化的行数与行高）。
    #[allow(clippy::too_many_arguments)]
    fn prepare_mask(
        &mut self,
        raw_dirty: [i32; 4],
        bounds: [i32; 4],
        text: &[u16],
        size: i32,
        bold: bool,
        face: FontFace,
        flags: u32,
        cacheable: bool,
    ) -> ([i32; 4], [i32; 2], Option<(i32, i32)>) {
        // 同一条文字（例如 16 层阴影的各个偏移）只有位置不同：字形遮罩可以直接
        // 复用，按整数偏移读取覆盖度，省掉重复的 DirectWrite 排版与栅格化。
        let reused = if cacheable {
            self.last_mask.as_ref().and_then(|cache| {
                if !cache.matches(text, bounds, size, bold, face, flags) {
                    return None;
                }
                let shift_x = bounds[0] - cache.anchor[0];
                let shift_y = bounds[1] - cache.anchor[1];
                if shift_x.abs() > 32 || shift_y.abs() > 32 {
                    return None;
                }
                // 这一块要读取的源区域必须落在上次真正画进遮罩的区域里。
                let source = [
                    raw_dirty[0] - shift_x,
                    raw_dirty[1] - shift_y,
                    raw_dirty[2] - shift_x,
                    raw_dirty[3] - shift_y,
                ];
                let inside = source[0] >= cache.dirty[0]
                    && source[1] >= cache.dirty[1]
                    && source[2] <= cache.dirty[2]
                    && source[3] <= cache.dirty[3];
                inside.then_some((cache.dirty, [shift_x, shift_y]))
            })
        } else {
            None
        };
        if let Some((sample_rect, shift)) = reused {
            return (sample_rect, shift, None);
        }
        let dc = self.mask.dc;
        let rendered = self
            .text_engine
            .as_ref()
            .and_then(|engine| {
                engine.mask(
                    dc,
                    raw_dirty,
                    bounds,
                    text,
                    self.style(size, bold, face),
                    flags,
                )
            })
            .unwrap_or_else(|| {
                let font = self.fallback_font(text, size, bold, face);
                self.gdi_mask(dc, raw_dirty, bounds, text, font, flags)
            });
        if cacheable {
            self.last_mask = Some(TextMaskCache {
                text: text.to_vec(),
                size,
                bold,
                face,
                flags,
                width: bounds[2] - bounds[0],
                height: bounds[3] - bounds[1],
                anchor: [bounds[0], bounds[1]],
                dirty: raw_dirty,
            });
        } else {
            // 带描边或逐字显现的文字也会写遮罩，旧缓存不再可信。
            self.last_mask = None;
        }
        (raw_dirty, [0, 0], Some(rendered))
    }

    /// 带多层软阴影的文字：把 `taps` 各层（各自的偏移与不透明度）烘焙成一张
    /// 预乘位图并缓存，再与正文一次合成。
    ///
    /// 与逐层叠画的一致性：阴影层逐层 `blend` 对颜色通道等价于按 `1-(1-a_i)`
    /// 连乘；烘焙层用同一套 `blend` 逐层累加后一次 AlphaBlend，层数、偏移、
    /// 每层不透明度与逐层画完全相同，只有 8 位舍入可能差 1 级。
    ///
    /// 正文走无描边的纯色字形（上游全屏字幕条/警频路径）。
    #[allow(clippy::too_many_arguments)]
    pub fn shadowed_text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 4],
        taps: &[(i32, i32, u8)],
        shadow: [u8; 3],
    ) {
        self.shadowed_text_with(text, bounds, size, bold, flags, color, taps, shadow, false);
    }

    /// 带多层软阴影 + 经典描边环的文字（经典字幕非 NPC 路径）。
    ///
    /// 上游 `GameSubCaption` 的电台/播客字幕同时有 16 层柔光阴影和描边；
    /// 阴影层与 [`Self::shadowed_text`] 相同，正文改走带描边环的 `draw_text`。
    #[allow(clippy::too_many_arguments)]
    pub fn shadowed_outline_text(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 4],
        taps: &[(i32, i32, u8)],
        shadow: [u8; 3],
    ) {
        self.shadowed_text_with(text, bounds, size, bold, flags, color, taps, shadow, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn shadowed_text_with(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        color: [u8; 4],
        taps: &[(i32, i32, u8)],
        shadow: [u8; 3],
        outline: bool,
    ) {
        if self.gpu.is_some() {
            let family = self.font_family.clone();
            let request = super::gpu::GpuShadowRequest {
                text,
                bounds,
                size,
                bold,
                flags,
                color,
                taps,
                shadow,
                family: &family,
                italic: self.italic,
                latin_split: self.latin_split,
                spacing: self.letter_spacing,
                view: self.view,
                canvas: [self.width, self.height],
                clip: self.clip_rect,
                output_clip: self.output_clip,
                text_clip: self.text_clip,
                outline,
            };
            let engine = self.text_engine.clone();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.draw_shadowed_text(&engine, &request);
            }
            return;
        }
        if !self.shadow_layer(text, bounds, size, bold, flags, color[3], taps, shadow) {
            return;
        }
        let [b, g, r, opacity] = color;
        if outline {
            // 正文叠在阴影之上：带描边环的经典文字口径。
            self.draw_text(
                text,
                bounds,
                size,
                bold,
                FontFace::Subtitle,
                flags,
                [b, g, r, opacity],
                None,
                false,
            );
        } else {
            // 正文叠在阴影之上（命中 `last_mask`，只走一次覆盖率合成）。
            self.plain_text(text, bounds, size, bold, flags, [b, g, r, opacity]);
        }
    }

    /// 只画柔光阴影层（GDI 路径）；正文由调用方按描边/纯色口径另行叠上。
    #[allow(clippy::too_many_arguments)]
    fn shadow_layer(
        &mut self,
        text: &[u16],
        bounds: [i32; 4],
        size: i32,
        bold: bool,
        flags: u32,
        opacity: u8,
        taps: &[(i32, i32, u8)],
        shadow: [u8; 3],
    ) -> bool {
        if opacity == 0
            || text.is_empty()
            || taps.is_empty()
            || bounds[0] >= bounds[2]
            || bounds[1] >= bounds[3]
        {
            return false;
        }
        let face = FontFace::Subtitle;
        let [clip_top, clip_bottom] = self.text_clip.unwrap_or([0, self.height]);
        let rect_clip = self.clip_rect.unwrap_or([0, 0, self.view[0], self.view[1]]);
        let left = bounds[0].max(0).max(rect_clip[0]);
        let top = bounds[1].max(0).max(clip_top).max(rect_clip[1]);
        let right = bounds[2].min(self.width).min(rect_clip[2]);
        let bottom = bounds[3]
            .min(self.height)
            .min(clip_bottom)
            .min(rect_clip[3]);
        if left >= right || top >= bottom {
            return false;
        }
        // 正文遮罩：与纯色文字同一套栅格化口径（无描边、可复用）。
        let raw_dirty = [left, top, right, bottom];
        let (sample_rect, shift, _) =
            self.prepare_mask(raw_dirty, bounds, text, size, bold, face, flags, true);
        // 阴影覆盖区 = 正文区域按最大偏移量外扩，并夹到画布与裁剪区。
        let (pad_x, pad_y) = taps.iter().fold((0, 0), |(px, py), &(dx, dy, _)| {
            (px.max(dx.abs()), py.max(dy.abs()))
        });
        let region = [
            (left - pad_x).max(0).max(rect_clip[0]),
            (top - pad_y).max(0).max(clip_top).max(rect_clip[1]),
            (right + pad_x).min(self.width).min(rect_clip[2]),
            (bottom + pad_y)
                .min(self.height)
                .min(clip_bottom)
                .min(rect_clip[3]),
        ];
        if region[0] < region[2] && region[1] < region[3] {
            let key = ShadowKey {
                text: text.to_vec(),
                size,
                bold,
                flags,
                bounds,
                region,
                spacing: self.letter_spacing,
                latin_split: self.latin_split,
                italic: self.italic,
                taps: taps.to_vec(),
                alpha: opacity,
                shadow,
            };
            if self.shadow_key.as_ref() != Some(&key) {
                if self.bake_shadow(&key, sample_rect, shift) {
                    self.shadow_key = Some(key);
                } else {
                    self.shadow_key = None;
                }
            }
            self.blit_shadow(region);
        }
        true
    }

    /// 把 `taps` 各层累加进 `shadow_bitmap`（只在缓存键变化时调用）。
    /// 返回是否烘焙成功；失败时下次重新尝试。
    fn bake_shadow(&mut self, key: &ShadowKey, sample_rect: [i32; 4], shift: [i32; 2]) -> bool {
        let [rx, ry, rright, rbottom] = key.region;
        let width = (rright - rx) as i32;
        let height = (rbottom - ry) as i32;
        if width <= 0 || height <= 0 {
            return false;
        }
        let recreate = self
            .shadow_bitmap
            .as_ref()
            .is_none_or(|bitmap| bitmap.width < width || bitmap.height < height);
        if recreate {
            match Bitmap::new(width, height) {
                Ok(bitmap) => self.shadow_bitmap = Some(bitmap),
                Err(_) => {
                    self.shadow_bitmap = None;
                    return false;
                }
            }
        }
        let mask_stride = self.width as usize;
        let mask_pixels = self.mask.pixels();
        let sample = |x: i32, y: i32| -> u8 {
            let sx = x - shift[0];
            let sy = y - shift[1];
            if sx < sample_rect[0]
                || sy < sample_rect[1]
                || sx >= sample_rect[2]
                || sy >= sample_rect[3]
            {
                return 0;
            }
            mask_pixels[sy as usize * mask_stride + sx as usize][0]
        };
        let Some(bitmap) = self.shadow_bitmap.as_mut() else {
            return false;
        };
        let stride = bitmap.width as usize;
        let pixels = bitmap.pixels_mut();
        let (uw, uh) = (width as usize, height as usize);
        for row in 0..uh {
            let cy = ry + row as i32;
            let start = row * stride;
            pixels[start..start + uw].fill([0; 4]);
            for col in 0..uw {
                let cx = rx + col as i32;
                let mut acc: u32 = 0;
                for &(dx, dy, tap_alpha) in &key.taps {
                    let fill = sample(cx - dx, cy - dy);
                    if fill == 0 {
                        continue;
                    }
                    // 与 `blend` 相同：源叠在目标上 = a + acc*(255-a)/255。
                    let alpha = u32::from(premultiply(fill, tap_alpha));
                    acc = alpha + u32::from(premultiply(acc.min(255) as u8, (255 - alpha) as u8));
                }
                if acc > 0 {
                    let alpha = acc.min(255) as u8;
                    pixels[start + col] = [
                        premultiply(key.shadow[0], alpha),
                        premultiply(key.shadow[1], alpha),
                        premultiply(key.shadow[2], alpha),
                        alpha,
                    ];
                }
            }
        }
        true
    }

    /// 把烘焙好的阴影位图按 AlphaBlend 叠到画布（预乘源叠在预乘目标上）。
    fn blit_shadow(&mut self, region: [i32; 4]) {
        let Some(bitmap) = self.shadow_bitmap.as_ref() else {
            return;
        };
        let width = region[2] - region[0];
        let height = region[3] - region[1];
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            // 画布此前由 CPU 直接写入 DIB 内存，先冲刷 GDI 批处理再混合。
            GdiFlush();
            AlphaBlend(
                self.canvas.dc,
                region[0],
                region[1],
                width,
                height,
                bitmap.dc,
                0,
                0,
                width,
                height,
                blend,
            );
            GdiFlush();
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
    ) -> (i32, i32) {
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
        let height = metrics.tmHeight.max(1);
        let lines = ((bounds[3] - bounds[1] + height - 1) / height).max(1);
        (height, lines)
    }

    /// 把这一帧左上角 `[width, height]` 的一块画到目标画布的 `(x, y)`。
    ///
    /// 位置预览节流重排时沿用上一帧：旧帧比现在的框大时只画进框里，
    /// 免得旧内容溢出到框外（框缩小时按游戏的口径裁掉，多出来的地方
    /// 本来也放不下）。
    pub fn blit_part(&self, target: HDC, x: i32, y: i32, width: i32, height: i32) {
        let width = width.clamp(0, self.width);
        let height = height.clamp(0, self.height);
        if width <= 0 || height <= 0 {
            return;
        }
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
                width,
                height,
                self.canvas.dc,
                0,
                0,
                width,
                height,
                blend,
            )
        };
    }

    pub fn fill(&mut self, [left, top, right, bottom]: [i32; 4], [b, g, r, a]: [u8; 4]) {
        let clip = self.output_clip;
        if let Some(gpu) = self.gpu.as_mut() {
            // 与 GDI `fill` 一致：只受画布容量约束（整帧 reveal 裁剪除外）。
            gpu.fill([left, top, right, bottom], [b, g, r, a], clip);
            return;
        }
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

    /// 提交一帧。`Deferred` 表示本帧没提交（`DXGI_ERROR_WAS_STILL_DRAWING`），
    /// 不是失败：调用方下一帧必须重试，不能把它当成「已经上屏」。
    pub fn present(&mut self, hwnd: HWND, x: i32, y: i32) -> PresentStatus {
        let view = self.view;
        if let Some(gpu) = self.gpu.as_mut() {
            return match gpu.present(x, y, view) {
                crate::present_policy::PresentOutcome::Presented => PresentStatus::Presented,
                crate::present_policy::PresentOutcome::Retry => PresentStatus::Deferred,
                crate::present_policy::PresentOutcome::Recoverable
                | crate::present_policy::PresentOutcome::Fatal => PresentStatus::Failed,
            };
        }
        let where_to = POINT { x, y };
        // 只提交本帧用到的那一块（左上角），位图本身可以比它大。
        let size = SIZE {
            cx: self.view[0],
            cy: self.view[1],
        };
        let origin = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let updated = unsafe {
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
        };
        if updated {
            PresentStatus::Presented
        } else {
            PresentStatus::Failed
        }
    }
}

/// 一次提交的结局：`Presented` 已上屏，`Deferred` 本帧没提交（下一帧重试），
/// `Failed` 提交失败（设备丢失或回退 GDI）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentStatus {
    Presented,
    Deferred,
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_solid_rect_fill_blends_premultiplied_pixels() {
        let mut surface = Surface::new(8, 4).expect("surface");
        surface.resize(4, 2).expect("view");
        surface.fill_rect([0, 0, 4, 2], [10, 20, 30], 255);
        {
            let pixels = surface.canvas.pixels();
            assert_eq!(pixels[0], [10, 20, 30, 255]);
            assert_eq!(pixels[4], [10, 20, 30, 255]);
            // 只填 view 区域，容量里超出 view 的像素保持透明。
            assert_eq!(pixels[5], [0, 0, 0, 0]);
        }
        surface.fill_rect([0, 0, 1, 1], [0, 0, 0], 128);
        let pixel = surface.canvas.pixels()[0];
        assert_eq!(pixel[3], 255);
        assert!(pixel[0] < 10 && pixel[1] < 20 && pixel[2] < 30);
    }

    #[test]
    fn a_smaller_resize_keeps_the_bitmap_and_only_shrinks_the_view() {
        let mut surface = Surface::new(200, 120).expect("surface");
        surface.resize(160, 90).expect("shrink");
        assert_eq!(surface.size(), [160, 90]);
        // 位图容量不回收：动画期间尺寸来回变化时不会重建设备上下文。
        assert_eq!(surface.capacity(), [200, 120]);
        surface.resize(240, 90).expect("grow");
        assert_eq!(surface.size(), [240, 90]);
        assert_eq!(surface.capacity(), [240, 120]);
    }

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
    lead_ink: InkInset,
    text_width: i32,
    text_ink: InkInset,
    /// 行尾槽位（尾音符）的宽度，0 表示没有。
    trail_width: i32,
    trail_ink: InkInset,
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
        trail_width: i32,
    ) -> Self {
        Self::measure_impl(
            surface,
            text,
            width,
            font,
            bold,
            [lead_width, lead_height],
            InkInset::default(),
            gap,
            trail_width,
            InkInset::default(),
            false,
        )
    }

    /// 与 `measure` 相同，但按字形 ink 边界排布前后槽位（歌词音符行用）。
    ///
    /// `lead_ink` / `trail_ink` 是音符字形在各自槽位里的 ink 内缩；首行文字的
    /// ink 内缩在内部按实际绘制的字体/盒宽量出。两侧视觉空隙因此都等于 `gap`，
    /// advance 口径下「尾音符前比首音符前大」的不对称被消掉。
    #[allow(clippy::too_many_arguments)]
    pub fn measure_inked(
        surface: &mut Surface,
        text: &[u16],
        width: i32,
        font: i32,
        bold: bool,
        [lead_width, lead_height]: [i32; 2],
        lead_ink: InkInset,
        gap: i32,
        trail_width: i32,
        trail_ink: InkInset,
    ) -> Self {
        Self::measure_impl(
            surface,
            text,
            width,
            font,
            bold,
            [lead_width, lead_height],
            lead_ink,
            gap,
            trail_width,
            trail_ink,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_impl(
        surface: &mut Surface,
        text: &[u16],
        width: i32,
        font: i32,
        bold: bool,
        [lead_width, lead_height]: [i32; 2],
        lead_ink: InkInset,
        gap: i32,
        trail_width: i32,
        trail_ink: InkInset,
        with_ink: bool,
    ) -> Self {
        let newline = text
            .iter()
            .position(|&unit| unit == 10 || unit == 13)
            .unwrap_or(text.len());
        // 行尾槽位也要从首行的可用宽度里扣掉，否则首行会被尾音符挤出边界。
        let trail = if trail_width > 0 {
            gap + trail_width
        } else {
            0
        };
        let fit = surface.fitted_units(
            &text[..newline],
            width - lead_width - gap - trail,
            font,
            bold,
        );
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
        // 首行文字按 `LEFT | SINGLE | MIDDLE` 画在宽 `text_width` 的盒里，
        // 用同一口径量字形 ink 内缩（取不到度量时是 (0,0)，退回 advance）。
        let text_ink = if with_ink {
            surface.text_ink(first, font, bold, text_width, LEFT | SINGLE | MIDDLE)
        } else {
            InkInset::default()
        };
        let first_height = surface
            .measure(first, width, font, bold, SINGLE)
            .max(lead_height);
        let height =
            first_height + surface.measure(&text[rest_start..], width, font, bold, CENTER | WRAP);
        Self {
            first_end: end,
            rest_start,
            lead_width,
            lead_ink,
            text_width,
            text_ink,
            trail_width: trail_width.max(0),
            trail_ink,
            gap,
            first_height,
            height,
        }
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// 首行的高度（音符行里首行独占一行）。
    pub fn first_height(&self) -> i32 {
        self.first_height
    }

    /// 四块矩形：前置槽位、首行文字、行尾槽位、后续行。
    pub fn bounds(&self, bounds: [i32; 4]) -> [[i32; 4]; 4] {
        self.aligned_bounds(bounds, true)
    }

    pub fn left_bounds(&self, bounds: [i32; 4]) -> [[i32; 4]; 4] {
        self.aligned_bounds(bounds, false)
    }

    fn aligned_bounds(&self, bounds: [i32; 4], centered: bool) -> [[i32; 4]; 4] {
        crate::lyric_layout::inline_rects_ink(
            bounds,
            self.lead_width,
            self.lead_ink,
            self.text_width,
            self.text_ink,
            self.trail_width,
            self.trail_ink,
            self.gap,
            self.first_height,
            centered,
        )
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

fn width_key(
    units: impl Iterator<Item = u16>,
    len: usize,
    size: i32,
    bold: bool,
    spacing: i32,
    latin_split: bool,
    italic: bool,
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(len as u64);
    for unit in units {
        mix(u64::from(unit));
    }
    mix(u64::from(size as u32));
    mix(u64::from(bold));
    mix(u64::from(spacing as u32));
    mix(u64::from(latin_split));
    mix(u64::from(italic));
    hash
}

/// 排版缓存的键：在 `width_key`（文本 + 字号/字重/字间距/中英分排/斜体）之上
/// 再混入调用类别与附加参数（可用宽度、对齐标志），保证三类结果互不撞键。
/// 注意 `width_key` 不含字体族——字体族切换走 `clear_fonts` 整体清空缓存。
#[allow(clippy::too_many_arguments)]
fn layout_key(
    units: impl Iterator<Item = u16>,
    len: usize,
    size: i32,
    bold: bool,
    spacing: i32,
    latin_split: bool,
    italic: bool,
    extra: [u64; 3],
) -> u64 {
    let mut hash = width_key(units, len, size, bold, spacing, latin_split, italic);
    for value in extra {
        hash ^= value;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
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
