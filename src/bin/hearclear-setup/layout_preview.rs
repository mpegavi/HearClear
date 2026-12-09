use super::window::control;
use hearclear::{
    hud_layout::{HudLayout, HudPanel, Module},
    HudPosition, Result, Settings, SubtitleStyles,
};
use std::{cell::RefCell, mem::zeroed};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Input::KeyboardAndMouse::{
                ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP,
            },
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("HearClearLayoutPreview");
const WIDTH: i32 = 512;
const HEIGHT: i32 = 288;
const DESIGN: [i32; 2] = [1920, 1080];

pub(super) struct LayoutPreview {
    pub hwnd: HWND,
    state: Box<RefCell<State>>,
}

struct State {
    settings: Settings,
    layout: Option<HudLayout>,
    selected: Option<Module>,
    drag_offset: Option<[i32; 2]>,
}

impl LayoutPreview {
    pub fn create(parent: HWND, module: HINSTANCE, settings: &Settings) -> Result<Self> {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hCursor: unsafe { LoadCursorW(0, IDC_SIZEALL) },
            lpszClassName: CLASS,
            ..unsafe { zeroed() }
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let hwnd = control(
            parent,
            module,
            CLASS,
            WS_TABSTOP,
            [20, 106, WIDTH, HEIGHT],
            0,
            "字幕位置预览",
        )?;
        let state = Box::new(RefCell::new(State {
            settings: settings.clone(),
            layout: None,
            selected: None,
            drag_offset: None,
        }));
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*state as *const RefCell<State>) as isize,
            )
        };
        redraw(hwnd);
        Ok(Self { hwnd, state })
    }

    pub fn refresh(&self, mut settings: Settings, layout: Option<HudLayout>) {
        self.apply_positions(&mut settings.subtitle_styles);
        let mut state = self.state.borrow_mut();
        state.settings = settings;
        state.layout = layout;
        redraw(self.hwnd);
    }

    pub fn apply_positions(&self, styles: &mut SubtitleStyles) {
        let state = self.state.borrow();
        for module in Module::ALL {
            styles.blocks.get_mut(module).position =
                state.settings.subtitle_styles.blocks.get(module).position;
        }
    }

    pub fn reset(&self) {
        let mut state = self.state.borrow_mut();
        for module in Module::ALL {
            state
                .settings
                .subtitle_styles
                .blocks
                .get_mut(module)
                .position = None;
        }
        redraw(self.hwnd);
    }
}

impl Drop for LayoutPreview {
    fn drop(&mut self) {
        unsafe {
            if GetWindowLongPtrW(self.hwnd, GWLP_USERDATA)
                == (&*self.state as *const RefCell<State>) as isize
            {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

impl State {
    fn bounds(&self, module: Module) -> [i32; 4] {
        let [x, y, width, height] =
            HudPanel::place(module, DESIGN, &self.settings, self.layout.as_ref()).bounds;
        [
            x * WIDTH / DESIGN[0],
            y * HEIGHT / DESIGN[1],
            ((x + width) * WIDTH / DESIGN[0]),
            ((y + height) * HEIGHT / DESIGN[1]),
        ]
    }

    fn order(&self) -> impl DoubleEndedIterator<Item = Module> {
        let selected = self.selected;
        Module::ALL
            .into_iter()
            .filter(move |module| Some(*module) != selected)
            .chain(selected)
    }

    fn move_to(&mut self, module: Module, [x, y]: [i32; 2]) {
        let from_point = |x: i32, y: i32, [w, h]: [i32; 2]| HudPosition {
            x: (f64::from(x) / f64::from(w)).clamp(0.0, 1.0),
            y: (f64::from(y) / f64::from(h)).clamp(0.0, 1.0),
        };
        self.settings
            .subtitle_styles
            .blocks
            .get_mut(module)
            .position = Some(from_point(x, y, [WIDTH, HEIGHT]));
        let [x, y, _, _] =
            HudPanel::place(module, DESIGN, &self.settings, self.layout.as_ref()).bounds;
        self.settings
            .subtitle_styles
            .blocks
            .get_mut(module)
            .position = Some(from_point(x, y, DESIGN));
    }

    fn paint(&self, dc: HDC) {
        let canvas = rect([0, 0, WIDTH, HEIGHT]);
        let background = unsafe { CreateSolidBrush(0x0027211b) };
        let panel = unsafe { CreateSolidBrush(0x00443a30) };
        let border = unsafe { CreateSolidBrush(0x00736759) };
        let selected = unsafe { CreateSolidBrush(0x00b4d59b) };
        unsafe {
            FillRect(dc, &canvas, background);
            FrameRect(dc, &canvas, border);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00f6f4ed);
            let font = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
            for module in self.order() {
                let [left, top, right, bottom] = self.bounds(module);
                let area = rect([left, top, right, bottom]);
                FillRect(dc, &area, panel);
                FrameRect(
                    dc,
                    &area,
                    if Some(module) == self.selected {
                        selected
                    } else {
                        border
                    },
                );
                let label = match module {
                    Module::Dialogue => w!("电台字幕"),
                    Module::Lyrics => w!("音乐歌词"),
                    Module::Npc => w!("路人对白"),
                    Module::PoliceRadio => w!("警频播报"),
                    Module::PoliceStatus => w!("警情卡"),
                };
                let mut text = rect([left + 3, top, right - 3, bottom]);
                DrawTextW(
                    dc,
                    label,
                    -1,
                    &mut text,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
            SelectObject(dc, font);
            for brush in [background, panel, border, selected] {
                DeleteObject(brush);
            }
        }
    }
}

fn redraw(hwnd: HWND) {
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
}

fn rect([left, top, right, bottom]: [i32; 4]) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn point(lparam: LPARAM) -> [i32; 2] {
    [(lparam as i16).into(), ((lparam >> 16) as i16).into()]
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state =
        unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>).as_ref() };
    let Some(state) = state else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_ERASEBKGND => return 1,
        WM_GETDLGCODE => return (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
        WM_PAINT => {
            let mut painting = unsafe { zeroed() };
            let dc = unsafe { BeginPaint(hwnd, &mut painting) };
            if let Ok(state) = state.try_borrow() {
                state.paint(dc);
            }
            unsafe { EndPaint(hwnd, &painting) };
            return 0;
        }
        WM_LBUTTONDOWN => {
            let [x, y] = point(lparam);
            let selected = {
                let state = state.borrow();
                state.order().rev().find(|&module| {
                    let [left, top, right, bottom] = state.bounds(module);
                    (left..right).contains(&x) && (top..bottom).contains(&y)
                })
            };
            if let Some(module) = selected {
                let mut state = state.borrow_mut();
                let [left, top, _, _] = state.bounds(module);
                state.selected = Some(module);
                state.drag_offset = Some([x - left, y - top]);
                drop(state);
                unsafe {
                    SetFocus(hwnd);
                    SetCapture(hwnd);
                }
                redraw(hwnd);
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            let mut state = state.borrow_mut();
            if let (Some(module), Some([dx, dy])) = (state.selected, state.drag_offset) {
                let [x, y] = point(lparam);
                state.move_to(module, [x - dx, y - dy]);
                redraw(hwnd);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let dragging = state.borrow_mut().drag_offset.take().is_some();
            if dragging {
                unsafe { ReleaseCapture() };
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            state.borrow_mut().drag_offset = None;
            return 0;
        }
        WM_CHAR if wparam == usize::from(b' ') => {
            let mut state = state.borrow_mut();
            let index = Module::ALL
                .iter()
                .position(|module| Some(*module) == state.selected);
            state.selected =
                Some(Module::ALL[index.map_or(0, |index| (index + 1) % Module::ALL.len())]);
            redraw(hwnd);
            return 0;
        }
        WM_KEYDOWN => {
            let offset = match wparam as u16 {
                VK_LEFT => Some([-2, 0]),
                VK_RIGHT => Some([2, 0]),
                VK_UP => Some([0, -2]),
                VK_DOWN => Some([0, 2]),
                _ => None,
            };
            if let Some([dx, dy]) = offset {
                let mut state = state.borrow_mut();
                let module = state.selected.unwrap_or(Module::Dialogue);
                state.selected = Some(module);
                let [x, y, _, _] = state.bounds(module);
                state.move_to(module, [x + dx, y + dy]);
                redraw(hwnd);
                return 0;
            }
        }
        WM_NCDESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        },
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
