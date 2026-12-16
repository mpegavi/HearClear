//! 设置窗口的配色。
//!
//! 界面原本用系统默认配色：窗口底是白的，每个标签自己铺一层默认灰，分组框
//! 再叠一层灰，于是页面上像贴了好几块灰纸。这里只做一件事——把所有这些
//! 底色换成同一个颜色，只有输入框比底色亮一点，文字统一成一个前景色。
//!
//! 同时把进程切到 comctl32 v6 视觉样式（运行时清单，不用改打包）：按钮、
//! 页签、下拉框从此是扁平的现代外观，配深色主题时连边框都是发丝线，不再
//! 是立体的老式控件。

use std::{
    ffi::c_void,
    mem::size_of,
    path::PathBuf,
    ptr::null,
    sync::{Mutex, OnceLock},
};

use windows_sys::Win32::{
    Foundation::{BOOL, COLORREF, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM},
    Graphics::{
        Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE},
        Gdi::{
            CreateSolidBrush, SetBkColor, SetBkMode, SetTextColor, COLOR_WINDOW, HBRUSH, HDC,
            TRANSPARENT,
        },
    },
    System::ApplicationInstallationAndServicing::{ActivateActCtx, CreateActCtxW, ACTCTXW},
    UI::{
        Controls::{
            InitCommonControlsEx, SetWindowTheme, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
        },
        WindowsAndMessaging::{
            EnumChildWindows, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
            WM_CTLCOLORSCROLLBAR, WM_CTLCOLORSTATIC,
        },
    },
};

/// 进程默认激活上下文：`ACTCTX_FLAG_SET_PROCESS_DEFAULT`。
const SET_PROCESS_DEFAULT: u32 = 0x10;

/// 让本进程用 comctl32 v6 的控件外观。内容就是标准主题清单，写成文件后按
/// 激活上下文加载——不需要给 exe 配外部清单。
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="HearClear.Settings" version="1.0.0.0" processorArchitecture="*"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    (red as u32) | ((green as u32) << 8) | ((blue as u32) << 16)
}

/// 深色配色：整窗一个底色，输入框略亮，正文接近白。
///
/// 依次是：底色、输入框底色、文字色、次要文字色、进度条底槽色、强调色。
const DARK: (COLORREF, COLORREF, COLORREF, COLORREF, COLORREF, COLORREF) = (
    rgb(0x1b, 0x1a, 0x18),
    rgb(0x2d, 0x2b, 0x28),
    rgb(0xf1, 0xec, 0xe6),
    rgb(0xa6, 0x9d, 0x93),
    rgb(0x3a, 0x37, 0x33),
    rgb(0xf9, 0x73, 0x16),
);

/// 浅色配色：深色控件拿不到时用。同样只有输入框比底色亮。
const LIGHT: (COLORREF, COLORREF, COLORREF, COLORREF, COLORREF, COLORREF) = (
    rgb(0xfa, 0xf8, 0xf5),
    rgb(0xff, 0xff, 0xff),
    rgb(0x1f, 0x1d, 0x1a),
    rgb(0x6b, 0x66, 0x5f),
    rgb(0xe2, 0xdc, 0xd4),
    rgb(0xc2, 0x53, 0x0b),
);

struct Look {
    dark: bool,
    page: COLORREF,
    field: COLORREF,
    ink: COLORREF,
    dim: COLORREF,
    track: COLORREF,
    accent: COLORREF,
    page_brush: HBRUSH,
    field_brush: HBRUSH,
}

static LOOK: OnceLock<Look> = OnceLock::new();
/// 激活上下文要活到进程结束，清单文件也留着（系统在创建时会读它）。
static CONTEXT: Mutex<Option<(isize, PathBuf)>> = Mutex::new(None);

/// 窗口创建前调用一次。返回后配色与控件外观都已就位。
pub fn install() {
    let themed = act_context();
    let dark = themed;
    let (page, field, ink, dim, track, accent) = if dark { DARK } else { LIGHT };
    let look = Look {
        dark,
        page,
        field,
        ink,
        dim,
        track,
        accent,
        page_brush: unsafe { CreateSolidBrush(page) },
        field_brush: unsafe { CreateSolidBrush(field) },
    };
    if LOOK.set(look).is_ok() {
        if !themed {
            eprintln!("hearclear: using the classic control theme");
        }
    }
}

/// 窗口类的背景刷。界面会在它上面铺满整个客户区。
pub fn background_brush() -> HBRUSH {
    // 拿不到配色时退回系统底色，Windows 自己会画背景。
    LOOK.get()
        .map_or((COLOR_WINDOW + 1) as HBRUSH, |look| look.page_brush)
}

/// 窗口底色（RGB 分量），给设置页画色块时做半透明混合用。
pub fn page_rgb() -> [u8; 3] {
    let page = LOOK.get().map_or(rgb(0x1b, 0x1a, 0x18), |look| look.page);
    [page as u8, (page >> 8) as u8, (page >> 16) as u8]
}

/// 窗口底色。
pub fn page() -> COLORREF {
    LOOK.get().map_or(rgb(0x1b, 0x1a, 0x18), |look| look.page)
}

/// 输入框底色（自绘下拉列表、色块的内底色）。
pub fn field() -> COLORREF {
    LOOK.get().map_or(rgb(0x2d, 0x2b, 0x28), |look| look.field)
}

/// 正文文字色。
pub fn ink() -> COLORREF {
    LOOK.get().map_or(rgb(0xf1, 0xec, 0xe6), |look| look.ink)
}

/// 自绘列表高亮项的前景/背景色。
pub fn selection() -> (COLORREF, COLORREF) {
    match LOOK.get() {
        Some(look) if look.dark => (look.accent, look.page),
        Some(look) => (look.accent, rgb(0xff, 0xff, 0xff)),
        None => (rgb(0x00, 0x78, 0xd7), rgb(0xff, 0xff, 0xff)),
    }
}

/// 输入有误时色块边框的颜色。
pub fn warning() -> COLORREF {
    rgb(0xd9, 0x5a, 0x4a)
}

/// 进度条的填充色：深色底上是暖橙，浅色底上是压深一档的橙。
pub fn accent() -> COLORREF {
    LOOK.get().map_or(rgb(0xf9, 0x73, 0x16), |look| look.accent)
}

/// 进度条的底槽色：比窗口底色亮一点，空的时候也看得出进度条在哪。
pub fn track() -> COLORREF {
    LOOK.get().map_or(rgb(0x3a, 0x37, 0x33), |look| look.track)
}

/// 窗口建好后调用：标题栏跟配色，子控件换成对应的主题外观。
pub fn apply(window: HWND) {
    let Some(look) = LOOK.get() else { return };
    if look.dark {
        // DWMWA_USE_IMMERSIVE_DARK_MODE 在旧系统上会失败：标题栏保持系统配色，
        // 其余部分不受影响。
        let on: i32 = 1;
        unsafe {
            DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                &on as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
        }
    }
    let sub_app = if look.dark {
        wide("DarkMode_Explorer")
    } else {
        wide("Explorer")
    };
    unsafe {
        SetWindowTheme(window, sub_app.as_ptr(), null());
        EnumChildWindows(window, Some(theme_child), 0);
    }
}

unsafe extern "system" fn theme_child(child: HWND, _: LPARAM) -> BOOL {
    // `apply` 已经把着色规则存进静态表，这里只按同一套规则套用。
    let sub_app = match LOOK.get() {
        Some(look) if look.dark => wide("DarkMode_Explorer"),
        Some(_) => wide("Explorer"),
        None => return 1,
    };
    SetWindowTheme(child, sub_app.as_ptr(), null());
    1
}

/// 处理 `WM_CTLCOLOR*`：标签、分组框、按钮铺同一个底色，输入框铺亮一档的
/// 底色并统一文字颜色。返回 `None` 表示这条消息不归这里管。
pub fn handle_color(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let look = LOOK.get()?;
    let device = wparam as HDC;
    let (page, brush) = match message {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORSCROLLBAR => {
            (look.page, look.page_brush)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => (look.field, look.field_brush),
        _ => return None,
    };
    // 说明文字（灰字提示）比正式标签淡一档，页面才有主次。
    let ink = if message == WM_CTLCOLORSTATIC && super::ui::is_dim(lparam as HWND) {
        look.dim
    } else {
        look.ink
    };
    unsafe {
        SetTextColor(device, ink);
        SetBkColor(device, page);
        if message == WM_CTLCOLORSTATIC {
            // 标签不留背景，露出窗口自己铺的底色，字之间不会有色块。
            SetBkMode(device, TRANSPARENT as i32);
        }
    }
    Some(brush as LRESULT)
}

/// 声明 comctl32 v6 依赖并激活。失败时控件退回经典外观，界面依然可用。
fn act_context() -> bool {
    let path = std::env::temp_dir().join("hearclear-settings-comctl.manifest");
    if std::fs::write(&path, MANIFEST).is_err() {
        return false;
    }
    let source = wide(&path.to_string_lossy());
    let request = ACTCTXW {
        cbSize: size_of::<ACTCTXW>() as u32,
        dwFlags: SET_PROCESS_DEFAULT,
        lpSource: source.as_ptr(),
        wProcessorArchitecture: 0,
        wLangId: 0,
        lpAssemblyDirectory: null(),
        lpResourceName: null(),
        lpApplicationName: null(),
        hModule: 0,
    };
    unsafe {
        let handle = CreateActCtxW(&request);
        if handle == INVALID_HANDLE_VALUE {
            eprintln!("hearclear: no activation context for the common controls");
            return false;
        }
        let mut cookie = 0;
        if ActivateActCtx(handle, &mut cookie) == 0 {
            eprintln!("hearclear: cannot activate the common controls");
            return false;
        }
        if let Ok(mut kept) = CONTEXT.lock() {
            *kept = Some((handle, path));
        }
        let controls = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&controls);
    }
    true
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
