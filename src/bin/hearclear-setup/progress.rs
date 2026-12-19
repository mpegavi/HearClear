//! 自己画的进度条。
//!
//! 系统自带的进度条（`msctls_progress32`）要 comctl32 v6 才好看，拿不到激活
//! 上下文时就是一块灰色条纹。这里自己画：一条圆角底槽加一段圆角填充，颜色
//! 跟窗口配色一致，深浅两套都跟着走。
//!
//! 总量未知的时候（比如正在解包、正在校验缓存）走一条来回滑的短条，那一段
//! 看起来像“还在动”，比一个卡住不动的条更让人放心。

use std::{mem::zeroed, ptr::null, sync::OnceLock};

use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, RoundRect,
            SelectObject, HDC, PAINTSTRUCT,
        },
        Media::{timeBeginPeriod, timeEndPeriod},
        System::SystemInformation::GetTickCount64,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, GetClientRect, GetWindowLongPtrW, KillTimer,
            RegisterClassW, SendMessageW, SetTimer, SetWindowLongPtrW, GWLP_USERDATA, WM_APP,
            WM_ERASEBKGND, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_CHILD, WS_VISIBLE,
        },
    },
};

use super::{theme, ui};
use hearclear::ui_motion;

/// 窗口类名。同一个类只注册一次。
const CLASS: *const u16 = w!("HearClearProgress");
/// 设置进度：`wparam` = 已完成，`lparam` = 总量（0 表示总量未知）。
const WM_SET_PROGRESS: u32 = WM_APP + 21;
/// 清空进度条，回到“还没开始”的样子。
const WM_CLEAR_PROGRESS: u32 = WM_APP + 22;
/// 动画用的计时器。
const TIMER: usize = 1;
/// 动画刷新间隔（毫秒，约 60fps）。
const TICK: u32 = 16;
/// 总量未知时一个来回的时长（毫秒）。
const GLIDE_PERIOD_MS: u64 = 1600;

struct State {
    done: u64,
    total: u64,
    /// 有任务在跑吗？没任务的时候进度条就是一条空槽，不做动画。
    busy: bool,
    /// 当前画出来的进度（0..=1），平滑追向 done/total，不跳变。
    shown: f32,
    /// 上一次推进/设值的时刻（毫秒），用来算平滑系数。
    last: u64,
    /// 是否为本控件抬高过系统计时器精度（销毁时要配对恢复）。
    high_resolution: bool,
}

impl State {
    /// 让 `shown` 追向真实进度；返回是否需要重画。
    fn advance(&mut self, now: u64) -> bool {
        let dt = now.saturating_sub(self.last).clamp(1, 100) as f32;
        self.last = now;
        if self.total == 0 {
            return false;
        }
        let target = (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32;
        let delta = target - self.shown;
        if delta.abs() < 0.0005 {
            if self.shown != target {
                self.shown = target;
                return true;
            }
            return false;
        }
        let factor = 1.0 - (-dt / 110.0).exp();
        self.shown = (self.shown + delta * factor).clamp(0.0, 1.0);
        if (target - self.shown).abs() < 0.0005 {
            self.shown = target;
        }
        true
    }
}

static REGISTERED: OnceLock<bool> = OnceLock::new();

/// 建一个进度条控件。
pub fn create(parent: HWND, module: HINSTANCE, bounds: [i32; 4]) -> Result<HWND, std::io::Error> {
    register(module);
    let [x, y, width, height] = ui::scale_bounds(bounds);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS,
            null(),
            WS_CHILD | WS_VISIBLE,
            x,
            y,
            width,
            height,
            parent,
            0,
            module,
            null(),
        )
    };
    if hwnd == 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        // 默认 15.6ms 的计时器粒度会把 16ms 的动画计时器抖成 15.6/31.2ms，
        // 进度条推进看起来一跳一跳的；控件存活期间临时抬高到 1ms。
        let high_resolution = timeBeginPeriod(1) == 0;
        let state = Box::into_raw(Box::new(State {
            done: 0,
            total: 0,
            busy: false,
            shown: 0.0,
            last: GetTickCount64(),
            high_resolution,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        SetTimer(hwnd, TIMER, TICK, None);
    }
    // 记下设计稿坐标：换了屏幕缩放，进度条要跟着别的控件一起搬。
    ui::remember(hwnd, bounds);
    Ok(hwnd)
}

/// 设定进度。`total` 为 0 表示总量未知（走动画）。
pub fn set(hwnd: HWND, done: u64, total: u64) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SendMessageW(hwnd, WM_SET_PROGRESS, done as WPARAM, total as LPARAM);
    }
}

/// 清空进度条。
pub fn clear(hwnd: HWND) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SendMessageW(hwnd, WM_CLEAR_PROGRESS, 0, 0);
    }
}

/// 注册窗口类。重复注册会被系统拒绝，忽略即可。
fn register(module: HINSTANCE) {
    REGISTERED.get_or_init(|| {
        let class = WNDCLASSW {
            // CS_HREDRAW | CS_VREDRAW
            style: 0x0002 | 0x0001,
            lpfnWndProc: Some(progress_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: 0,
            hCursor: 0,
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: CLASS,
        };
        unsafe {
            RegisterClassW(&class);
        }
        true
    });
}

unsafe extern "system" fn progress_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SET_PROGRESS => {
            let now = unsafe { GetTickCount64() };
            if let Some(state) = state_of(hwnd) {
                state.done = wparam as u64;
                state.total = lparam as u64;
                state.busy = true;
                state.last = now;
            }
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_CLEAR_PROGRESS => {
            let now = unsafe { GetTickCount64() };
            if let Some(state) = state_of(hwnd) {
                state.done = 0;
                state.total = 0;
                state.busy = false;
                state.shown = 0.0;
                state.last = now;
            }
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_TIMER => {
            // 总量未知时来回滑动；总量已知时平滑追值。到终态就停止重画，省电。
            let redraw = match state_of(hwnd) {
                Some(state) if state.busy => {
                    if state.total == 0 {
                        true
                    } else {
                        state.advance(unsafe { GetTickCount64() })
                    }
                }
                _ => false,
            };
            if redraw {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        // 自己画背景，别让系统擦一遍。
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe { paint(hwnd) };
            0
        }
        WM_NCDESTROY => unsafe {
            KillTimer(hwnd, TIMER);
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
            if !pointer.is_null() {
                let state = Box::from_raw(pointer);
                if state.high_resolution {
                    timeEndPeriod(1);
                }
                drop(state);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe fn state_of(hwnd: HWND) -> Option<&'static mut State> {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
    if pointer.is_null() {
        None
    } else {
        unsafe { pointer.as_mut() }
    }
}

/// 画一条圆角底槽，里面按比例填一段圆角。
unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rect: RECT = zeroed();
    unsafe { GetClientRect(hwnd, &mut rect) };
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        unsafe { EndPaint(hwnd, &ps) };
        return;
    }
    unsafe { fill(dc, 0, 0, width, height, theme::track()) };
    let (total, busy, shown) = unsafe { state_of(hwnd) }.map_or((0, false, 0.0), |state| {
        (state.total, state.busy, state.shown)
    });
    if busy {
        let (left, right) = if total == 0 {
            // 总量未知：一块短条在整条槽里柔和往返，到两端自然减速。
            let block = (width / 3).max(8).min(width);
            let travel = (width - block).max(0) as f32;
            let elapsed = unsafe { GetTickCount64() };
            let phase = (elapsed % GLIDE_PERIOD_MS) as f32 / GLIDE_PERIOD_MS as f32;
            let left = (ui_motion::ping_pong(phase) * travel).round() as i32;
            (left, (left + block).min(width))
        } else {
            (0, (width as f32 * shown.clamp(0.0, 1.0)).round() as i32)
        };
        if right > left {
            unsafe { fill(dc, left, 0, right, height, theme::accent()) };
        }
    }
    unsafe { EndPaint(hwnd, &ps) };
}

/// 画一段圆角色块。
unsafe fn fill(dc: HDC, left: i32, top: i32, right: i32, bottom: i32, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old = SelectObject(dc, brush);
        RoundRect(dc, left, top, right, bottom, bottom - top, bottom - top);
        SelectObject(dc, old);
        DeleteObject(brush);
    }
}
