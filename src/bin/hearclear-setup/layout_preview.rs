use super::window::{control, set_text};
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
                GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_LEFT, VK_RIGHT,
                VK_SHIFT, VK_UP,
            },
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("HearClearLayoutPreview");
const WIDTH: i32 = 512;
const HEIGHT: i32 = 288;
const DESIGN: [i32; 2] = [1920, 1080];
const HANDLE_WIDTH: i32 = 94;
const HANDLE_HEIGHT: i32 = 20;

pub(super) struct LayoutPreview {
    pub hwnd: HWND,
    state: Box<RefCell<State>>,
}

struct State {
    settings: Settings,
    layout: Option<HudLayout>,
    selected: Option<Module>,
    drag: Option<Drag>,
    viewport: [i32; 2],
    live_viewport: bool,
    canvas: [i32; 2],
    readout: HWND,
}

#[derive(Clone, Copy)]
struct Drag {
    start_cursor: [i32; 2],
    start_position: [i32; 2],
    saved_position: Option<HudPosition>,
    moved: bool,
}

impl LayoutPreview {
    pub fn create(
        parent: HWND,
        module: HINSTANCE,
        settings: &Settings,
        readout: HWND,
    ) -> Result<Self> {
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
            drag: None,
            viewport: DESIGN,
            live_viewport: false,
            canvas: [WIDTH, HEIGHT],
            readout,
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

    pub fn refresh(
        &self,
        mut settings: Settings,
        layout: Option<HudLayout>,
        viewport: Option<[i32; 2]>,
    ) {
        self.apply_positions(&mut settings.subtitle_styles);
        let mut state = self.state.borrow_mut();
        state.settings = settings;
        state.layout = layout;
        let viewport = viewport.filter(|&[w, h]| w > 0 && h > 0);
        state.viewport = viewport.unwrap_or(DESIGN);
        state.live_viewport = viewport.is_some();
        state.update_readout();
        redraw(self.hwnd);
    }

    pub fn resize(&self, [width, height]: [i32; 2]) {
        self.state.borrow_mut().canvas = [width, height];
        unsafe { MoveWindow(self.hwnd, 20, 106, width, height, 1) };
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
        state.update_readout();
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
    fn frame(&self) -> [i32; 4] {
        let [w, h] = self.viewport.map(f64::from);
        let [width, height] = self.canvas;
        let scale = (f64::from(width) / w).min(f64::from(height) / h);
        let display_width = ((w * scale).round() as i32).clamp(1, width);
        let display_height = ((h * scale).round() as i32).clamp(1, height);
        [
            (width - display_width) / 2,
            (height - display_height) / 2,
            display_width,
            display_height,
        ]
    }

    fn panel(&self, module: Module) -> HudPanel {
        HudPanel::place(module, self.viewport, &self.settings, self.layout.as_ref())
    }

    fn bounds(&self, module: Module) -> [i32; 4] {
        let [x, y, width, height] = self.panel(module).bounds;
        let [left, top, w, h] = self.frame();
        let [view_w, view_h] = self.viewport.map(f64::from);
        let screen_x = |x| left + (f64::from(x) * f64::from(w) / view_w).round() as i32;
        let screen_y = |y| top + (f64::from(y) * f64::from(h) / view_h).round() as i32;
        [
            screen_x(x),
            screen_y(y),
            screen_x(x + width),
            screen_y(y + height),
        ]
    }

    fn handle(&self, module: Module) -> [i32; 4] {
        let [left, top, _, bottom] = self.bounds(module);
        let top = if self.panel(module).top_inset.is_some() {
            top
        } else {
            bottom - HANDLE_HEIGHT
        };
        let [width, height] = self.canvas;
        let label_width = HANDLE_WIDTH.min(width);
        let label_height = HANDLE_HEIGHT.min(height);
        let left = left.clamp(0, width - label_width);
        let top = top.clamp(0, height - label_height);
        [left, top, left + label_width, top + label_height]
    }

    fn order(&self) -> impl DoubleEndedIterator<Item = Module> {
        let selected = self.selected;
        Module::ALL
            .into_iter()
            .filter(move |module| Some(*module) != selected)
            .chain(selected)
    }

    fn move_to(&mut self, module: Module, [x, y]: [f64; 2]) {
        let [w, h] = self.viewport.map(f64::from);
        self.settings
            .subtitle_styles
            .blocks
            .get_mut(module)
            .position = Some(HudPosition {
            x: (x / w).clamp(0.0, 1.0),
            y: (y / h).clamp(0.0, 1.0),
        });
        self.update_readout();
    }

    fn update_readout(&self) {
        let [w, h] = self.viewport;
        let source = if self.live_viewport {
            "游戏画面"
        } else {
            "参考画面"
        };
        let label = self.selected.map_or_else(
            || format!("{source} {w} × {h} · 选中区域查看坐标"),
            |module| {
                let panel = self.panel(module);
                let [x, top, _, height] = panel.bounds;
                let y = if panel.top_inset.is_some() {
                    top
                } else {
                    top + height
                };
                format!("{source} {w} × {h}    X {x} px    Y {y} px")
            },
        );
        set_text(self.readout, &label);
    }

    fn move_drag(&mut self, current: [i32; 2]) -> bool {
        let (Some(module), Some(drag)) = (self.selected, self.drag) else {
            return false;
        };
        if current == drag.start_cursor {
            if !drag.moved {
                return false;
            }
            self.settings
                .subtitle_styles
                .blocks
                .get_mut(module)
                .position = drag.saved_position;
            self.update_readout();
            return true;
        }
        let [_, _, w, h] = self.frame();
        let [view_w, view_h] = self.viewport;
        let x = f64::from(drag.start_position[0])
            + f64::from(current[0] - drag.start_cursor[0]) * f64::from(view_w) / f64::from(w);
        let y = f64::from(drag.start_position[1])
            + f64::from(current[1] - drag.start_cursor[1]) * f64::from(view_h) / f64::from(h);
        self.move_to(module, [x, y]);
        self.drag = Some(Drag {
            moved: true,
            ..drag
        });
        true
    }

    fn paint(&self, dc: HDC) {
        let [width, height] = self.canvas;
        let canvas = rect([0, 0, width, height]);
        let background = unsafe { CreateSolidBrush(0x0027211b) };
        let panel = unsafe { CreateSolidBrush(0x00443a30) };
        let border = unsafe { CreateSolidBrush(0x00736759) };
        let selected = unsafe { CreateSolidBrush(0x00b4d59b) };
        unsafe {
            FillRect(dc, &canvas, background);
            let [x, y, w, h] = self.frame();
            let game = rect([x, y, x + w, y + h]);
            FillRect(dc, &game, panel);
            FrameRect(dc, &game, border);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00f6f4ed);
            let font = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
            for module in self.order() {
                let area = rect(self.bounds(module));
                FrameRect(
                    dc,
                    &area,
                    if Some(module) == self.selected {
                        selected
                    } else {
                        border
                    },
                );
            }
            for module in self.order() {
                let [left, top, right, bottom] = self.handle(module);
                let hitbox = rect([left, top, right, bottom]);
                FillRect(dc, &hitbox, background);
                FrameRect(
                    dc,
                    &hitbox,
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
                let hit = |[left, top, right, bottom]: [i32; 4]| {
                    (left..right).contains(&x) && (top..bottom).contains(&y)
                };
                state
                    .order()
                    .rev()
                    .find(|&module| hit(state.handle(module)))
                    .or_else(|| {
                        state
                            .order()
                            .rev()
                            .find(|&module| hit(state.bounds(module)))
                    })
            };
            if let Some(module) = selected {
                let mut state = state.borrow_mut();
                let [left, top, _, _] = state.panel(module).bounds;
                state.selected = Some(module);
                state.drag = Some(Drag {
                    start_cursor: [x, y],
                    start_position: [left, top],
                    saved_position: state.settings.subtitle_styles.blocks.get(module).position,
                    moved: false,
                });
                state.update_readout();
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
            if state.borrow_mut().move_drag(point(lparam)) {
                redraw(hwnd);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let dragging = {
                let mut state = state.borrow_mut();
                if state.move_drag(point(lparam)) {
                    redraw(hwnd);
                }
                state.drag.take().is_some()
            };
            if dragging {
                unsafe { ReleaseCapture() };
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            state.borrow_mut().drag = None;
            return 0;
        }
        WM_CHAR if wparam == usize::from(b' ') => {
            let mut state = state.borrow_mut();
            let index = Module::ALL
                .iter()
                .position(|module| Some(*module) == state.selected);
            state.selected =
                Some(Module::ALL[index.map_or(0, |index| (index + 1) % Module::ALL.len())]);
            state.update_readout();
            redraw(hwnd);
            return 0;
        }
        WM_KEYDOWN => {
            let offset = match wparam as u16 {
                VK_LEFT => Some([-1, 0]),
                VK_RIGHT => Some([1, 0]),
                VK_UP => Some([0, -1]),
                VK_DOWN => Some([0, 1]),
                _ => None,
            };
            if let Some([dx, dy]) = offset {
                let mut state = state.borrow_mut();
                let module = state.selected.unwrap_or(Module::Dialogue);
                state.selected = Some(module);
                let [x, y, _, _] = state.panel(module).bounds;
                let step = if unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0 {
                    10
                } else {
                    1
                };
                state.move_to(module, [f64::from(x + dx * step), f64::from(y + dy * step)]);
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
