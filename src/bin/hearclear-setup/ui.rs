//! 设置界面的 DPI 感知与统一字体。
//!
//! 界面以前全部按 96 DPI 的裸像素写死，Windows 在 125%/150% 缩放的屏幕上只能把
//! 整窗拉伸成位图：文字发虚、控件边缘有锯齿，点击热区还会和看到的像素错开。
//! 这里把进程改成 per-monitor 感知，再由本模块统一做一次坐标换算，并按系统的
//! 消息字体创建一套随 DPI 变形的界面字体。

use std::{
    collections::HashMap,
    mem::{size_of, zeroed},
    sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering},
    sync::{Mutex, OnceLock},
};
use windows_sys::Win32::{
    Foundation::{BOOL, HWND, LPARAM},
    Graphics::Gdi::{
        CreateFontW, DeleteObject, GetStockObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        DEFAULT_CHARSET, DEFAULT_GUI_FONT, FW_NORMAL, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    },
    UI::{
        HiDpi::{
            GetDpiForSystem, SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        WindowsAndMessaging::{
            EnumChildWindows, GetParent, MoveWindow, SendMessageW, SystemParametersInfoW,
            NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, WM_SETFONT,
        },
    },
};

/// 设计稿使用的基准 DPI。所有界面坐标都按这个密度写。
const BASE_DPI: i32 = 96;

static DPI: AtomicI32 = AtomicI32::new(BASE_DPI);
static FONT: AtomicIsize = AtomicIsize::new(0);
static FONT_OWNED: AtomicBool = AtomicBool::new(false);
/// 设计稿尺寸的字体：给带各向异性映射的预览画布用，由映射负责放大。
static DESIGN_FONT: AtomicIsize = AtomicIsize::new(0);
/// 记住每个控件的设计稿坐标，DPI 变化后按新密度重新摆放。
static LAYOUTS: Mutex<Vec<(isize, [i32; 4])>> = Mutex::new(Vec::new());
/// 说明文字（灰字提示）的控件句柄；`theme::handle_color` 给它们用次要文字色。
static DIM_LABELS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// 字体预览用的字体句柄：按（字体名, 高度）缓存，进程结束时由系统回收。
static NAMED_FONTS: OnceLock<Mutex<HashMap<(String, i32), isize>>> = OnceLock::new();

/// 进程启动时调用一次：先声明 DPI 感知，再记下当前 DPI。
///
/// 必须在创建任何窗口之前调用，否则系统已经按旧模式缩放过了。
pub fn init() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    set_dpi(i32::try_from(unsafe { GetDpiForSystem() }).unwrap_or(BASE_DPI));
}

/// 当前 DPI。
pub fn dpi() -> i32 {
    DPI.load(Ordering::Relaxed)
}

/// 设计稿像素换算成屏幕像素。
pub fn scale(value: i32) -> i32 {
    let scaled = i64::from(value) * i64::from(dpi());
    let rounded = if scaled >= 0 {
        (scaled + i64::from(BASE_DPI) / 2) / i64::from(BASE_DPI)
    } else {
        (scaled - i64::from(BASE_DPI) / 2) / i64::from(BASE_DPI)
    };
    rounded as i32
}

/// 屏幕像素换算回设计稿像素。
pub fn unscale(value: i32) -> i32 {
    let scaled = i64::from(value) * i64::from(BASE_DPI);
    let rounded = if scaled >= 0 {
        (scaled + i64::from(dpi()) / 2) / i64::from(dpi())
    } else {
        (scaled - i64::from(dpi()) / 2) / i64::from(dpi())
    };
    rounded as i32
}

/// 换算一个矩形（设计稿像素）。
pub fn scale_bounds([x, y, width, height]: [i32; 4]) -> [i32; 4] {
    [
        scale(x),
        scale(y),
        scale(width).max(1),
        scale(height).max(1),
    ]
}

/// 换算一个尺寸（设计稿像素）。
pub fn scale_size([width, height]: [i32; 2]) -> [i32; 2] {
    [scale(width).max(1), scale(height).max(1)]
}

/// 更新 DPI，并按新密度重建界面字体。
pub fn set_dpi(dpi: i32) {
    let dpi = dpi.max(BASE_DPI);
    DPI.store(dpi, Ordering::Relaxed);
    rebuild_font();
}

/// 界面字体句柄。取不到系统消息字体时退回系统 GUI 字体。
pub fn font() -> HFONT {
    let handle = FONT.load(Ordering::Relaxed);
    if handle != 0 {
        return handle;
    }
    rebuild_font();
    FONT.load(Ordering::Relaxed)
}

/// 把界面字体刷到指定窗口。
pub fn apply_font(hwnd: HWND) {
    let font = font();
    if font != 0 {
        unsafe { SendMessageW(hwnd, WM_SETFONT, font as usize, 1) };
    }
}

/// 设计稿尺寸的字体句柄（不随 DPI 放大，由预览画布的映射负责缩放）。
pub fn design_font() -> HFONT {
    let handle = DESIGN_FONT.load(Ordering::Relaxed);
    if handle != 0 {
        return handle;
    }
    rebuild_design_font();
    DESIGN_FONT.load(Ordering::Relaxed)
}

/// 把界面字体刷到所有子窗口。
pub fn apply_font_to_children(parent: HWND) {
    unsafe {
        EnumChildWindows(parent, Some(apply_font_proc), 0);
    }
}

/// 把标签标成说明文字：文字用次要颜色，和正式标签区分开。
pub fn mark_dim(hwnd: HWND) {
    if let Ok(mut labels) = DIM_LABELS.lock() {
        let handle = hwnd;
        if !labels.contains(&handle) {
            labels.push(handle);
        }
    }
}

/// `theme::handle_color` 用：这个静态控件是不是说明文字。
pub fn is_dim(hwnd: HWND) -> bool {
    DIM_LABELS
        .lock()
        .map_or(false, |labels| labels.contains(&(hwnd as isize)))
}

/// 按字体名和高度取一个（缓存的）字体句柄，用于字体下拉列表和预览示例。
/// 取不到时退回界面字体。
pub fn named_font(face: &str, height: i32) -> HFONT {
    let key = (face.to_owned(), height);
    if let Some(cache) = NAMED_FONTS.get() {
        if let Ok(mut fonts) = cache.lock() {
            if let Some(&handle) = fonts.get(&key) {
                return handle as HFONT;
            }
            let wide: Vec<u16> = face.encode_utf16().chain(Some(0)).collect();
            let handle = unsafe {
                CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    FW_NORMAL as i32,
                    0,
                    0,
                    0,
                    u32::from(DEFAULT_CHARSET),
                    u32::from(OUT_DEFAULT_PRECIS),
                    u32::from(CLIP_DEFAULT_PRECIS),
                    u32::from(CLEARTYPE_QUALITY),
                    0,
                    wide.as_ptr(),
                )
            };
            if handle == 0 {
                return font();
            }
            fonts.insert(key, handle);
            return handle;
        }
    }
    font()
}

/// 记住控件的设计稿坐标，DPI 变化后按新密度重新摆放。
pub fn remember(hwnd: HWND, bounds: [i32; 4]) {
    if let Ok(mut layouts) = LAYOUTS.lock() {
        layouts.retain(|&(handle, _)| handle != hwnd as isize);
        layouts.push((hwnd as isize, bounds));
    }
}

/// 按当前 DPI 重新摆放所有记住的控件。
pub fn apply_layout(parent: HWND) {
    let Ok(layouts) = LAYOUTS.lock() else {
        return;
    };
    for &(handle, bounds) in layouts.iter() {
        let hwnd = handle as HWND;
        if unsafe { GetParent(hwnd) } != parent {
            continue;
        }
        let [x, y, width, height] = scale_bounds(bounds);
        unsafe { MoveWindow(hwnd, x, y, width, height, 1) };
    }
}

unsafe extern "system" fn apply_font_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    apply_font(hwnd);
    1
}

fn rebuild_font() {
    let previous = FONT.swap(0, Ordering::Relaxed);
    if previous != 0 && FONT_OWNED.swap(false, Ordering::Relaxed) {
        unsafe { DeleteObject(previous as HGDIOBJ) };
    }
    let font = build_font(true);
    if font == 0 {
        FONT.store(
            unsafe { GetStockObject(DEFAULT_GUI_FONT) },
            Ordering::Relaxed,
        );
        return;
    }
    FONT.store(font, Ordering::Relaxed);
    FONT_OWNED.store(true, Ordering::Relaxed);
    rebuild_design_font();
}

fn rebuild_design_font() {
    // 换 DPI 会重建一次：先放掉上一套，否则每次切屏都漏一个字体句柄。
    let previous = DESIGN_FONT.swap(0, Ordering::Relaxed);
    if previous != 0 {
        unsafe { DeleteObject(previous as HGDIOBJ) };
    }
    let font = build_font(false);
    if font != 0 {
        DESIGN_FONT.store(font, Ordering::Relaxed);
    }
}

/// 按系统消息字体建一套界面字体。`scaled` 为真时按当前 DPI 放大，
/// 否则保持设计稿尺寸（给预览画布的各向异性映射用）。
fn build_font(scaled: bool) -> HFONT {
    let mut metrics: NONCLIENTMETRICSW = unsafe { zeroed() };
    metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            0,
            &mut metrics as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void,
            0,
        )
    } != 0;
    if !ok {
        return 0;
    }
    let log = metrics.lfMessageFont;
    let mut face = log.lfFaceName;
    // 字体名必须是 NUL 结尾的，后面的残留字节清掉。
    if let Some(end) = face.iter().position(|&word| word == 0) {
        for word in face.iter_mut().skip(end) {
            *word = 0;
        }
    } else {
        face[face.len() - 1] = 0;
    }
    let height = if scaled {
        scale(log.lfHeight)
    } else {
        log.lfHeight
    };
    let width = if scaled {
        scale(log.lfWidth)
    } else {
        log.lfWidth
    };
    unsafe {
        CreateFontW(
            height,
            width,
            0,
            0,
            log.lfWeight,
            0,
            0,
            0,
            u32::from(log.lfCharSet),
            u32::from(log.lfOutPrecision),
            u32::from(log.lfClipPrecision),
            u32::from(log.lfQuality),
            u32::from(log.lfPitchAndFamily),
            face.as_ptr(),
        )
    }
}
