use super::{
    ui,
    window::{control, set_text},
};
use hearclear::{
    hud_layout::{footprint, scale_after_drag, wrap_after_drag, HudLayout, HudPanel, Module},
    HudPosition, HudSize, PreviewPainter, Result, Settings, SubtitleStyles,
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
const GRIP: i32 = 8;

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
    painter: PreviewPainter,
}

#[derive(Clone, Copy)]
enum Gesture {
    Move,
    Width,
    Height,
    Both,
}

impl Gesture {
    fn cursor(self) -> *const u16 {
        match self {
            Self::Move => IDC_SIZEALL,
            Self::Width => IDC_SIZEWE,
            Self::Height => IDC_SIZENS,
            Self::Both => IDC_SIZENWSE,
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    start_cursor: [i32; 2],
    bounds: [i32; 4],
    saved_position: Option<HudPosition>,
    saved_size: Option<HudSize>,
    saved_scale: Option<f64>,
    saved_wrap: Option<f64>,
    gesture: Gesture,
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
            selected: Some(Module::Dialogue),
            drag: None,
            viewport: DESIGN,
            live_viewport: false,
            canvas: [WIDTH, HEIGHT],
            readout,
            painter: PreviewPainter::default(),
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
        self.apply_layout(&mut settings.subtitle_styles);
        let mut state = self.state.borrow_mut();
        state.settings = settings;
        state.layout = layout;
        let viewport = viewport.filter(|&[w, h]| w > 0 && h > 0);
        state.viewport = viewport.unwrap_or(DESIGN);
        state.live_viewport = viewport.is_some();
        state.painter.clear();
        state.update_readout();
        redraw(self.hwnd);
    }

    pub fn resize(&self, [width, height]: [i32; 2]) {
        self.state.borrow_mut().canvas = [width, height];
        let [w, h] = ui::scale_size([width, height]);
        unsafe { MoveWindow(self.hwnd, ui::scale(20), ui::scale(106), w, h, 1) };
    }

    pub fn apply_layout(&self, styles: &mut SubtitleStyles) {
        let state = self.state.borrow();
        for module in Module::ALL {
            let draft = state.settings.subtitle_styles.blocks.get(module);
            let block = styles.blocks.get_mut(module);
            block.position = draft.position;
            block.size = draft.size;
            block.scale = draft.scale;
            block.wrap_width = draft.wrap_width;
        }
    }

    /// DPI 变化后重画一遍（字体和映射都变了）。
    pub fn repaint(&self) {
        redraw(self.hwnd);
    }

    pub fn reset(&self) {
        let mut state = self.state.borrow_mut();
        for module in Module::ALL {
            let block = state.settings.subtitle_styles.blocks.get_mut(module);
            block.position = None;
            block.size = None;
            block.scale = None;
            block.wrap_width = None;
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

    /// 「设计像素（1920×1080）→ 预览画布像素」的比例，和真实 HUD 的
    /// `min(视口宽/1920, 视口高/1080)` 同一口径。绘制与读数共用这一份。
    fn preview_scale(&self) -> f32 {
        let [_, _, frame_width, frame_height] = self.frame();
        (f64::from(frame_width) / 1920.0).min(f64::from(frame_height) / 1080.0) as f32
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
        let [left, top, _, _] = self.bounds(module);
        let top = top - HANDLE_HEIGHT;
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

    fn target(&self, [x, y]: [i32; 2]) -> Option<(Module, Gesture)> {
        if let Some(module) = self.selected {
            let [left, top, right, bottom] = self.bounds(module);
            let under_right =
                (x - right).abs() <= GRIP && (top - GRIP..=bottom + GRIP).contains(&y);
            let under_bottom =
                (y - bottom).abs() <= GRIP && (left - GRIP..=right + GRIP).contains(&x);
            // 打开了布局文件时，角上拖的是整块缩放，右边只给会换行的对白改宽度。
            // 高度跟着缩放走，不再单独拉。没有布局文件时仍是自由矩形。
            let laid_out = self.layout.is_some();
            let reflow = matches!(module, Module::Dialogue | Module::Npc);
            if let Some(gesture) = match (under_right, under_bottom, laid_out, reflow) {
                (true, true, true, _) => Some(Gesture::Both),
                (true, false, true, true) => Some(Gesture::Width),
                (_, true, true, _) | (true, false, true, false) => None,
                (true, true, false, _) => Some(Gesture::Both),
                (true, false, false, _) => Some(Gesture::Width),
                (false, true, false, _) => Some(Gesture::Height),
                _ => None,
            } {
                return Some((module, gesture));
            }
        }
        let hit = |[left, top, right, bottom]: [i32; 4]| {
            (left..right).contains(&x) && (top..bottom).contains(&y)
        };
        self.order()
            .rev()
            .find(|&module| hit(self.handle(module)))
            .or_else(|| self.order().rev().find(|&module| hit(self.bounds(module))))
            .map(|module| (module, Gesture::Move))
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

    fn update_readout(&mut self) {
        let [w, h] = self.viewport;
        let source = if self.live_viewport {
            "游戏画面"
        } else {
            "参考画面"
        };
        // 选中模块这块区域按当前设置能放下几行字幕：行高用真实字体量（与游戏内
        // 同一口径），读数直接取自预览画面那一帧（画面画几行就读到几行）。
        // 拖动改高度时跟着变；拖动中重排由 `PreviewPainter` 按固定间隔节流，
        // 节流期间画面与读数都沿用上一帧，松手后立刻排到最终状态。
        let lines = match self.selected {
            None => None,
            Some(Module::PoliceStatus) => {
                // 警情卡按内容条目排版，不是按行。
                Some("行数不适用（按内容条数）".to_owned())
            }
            Some(module) => {
                let mut panel = self.panel(module);
                let [left, top, right, bottom] = self.bounds(module);
                let box_size = [(right - left).max(1), (bottom - top).max(1)];
                let preview_scale = self.preview_scale();
                let lyrics_mode = self
                    .settings
                    .subtitle_styles
                    .lyrics_mode(self.layout.as_ref());
                panel.set_preview_geometry(box_size, preview_scale, lyrics_mode);
                let count = self.painter.caption_lines(
                    module,
                    &panel,
                    &self.settings,
                    self.layout.as_ref(),
                );
                Some(match count {
                    Some(count) => format!("可显示 {count} 行"),
                    None => "行数不适用".to_owned(),
                })
            }
        };
        let label = match self.selected {
            None => format!("{source} {w} × {h} · 点选区域查看位置"),
            Some(module) => {
                let panel = self.panel(module);
                let [x, top, width, height] = panel.bounds;
                let y = if panel.top_inset.is_some() {
                    top
                } else {
                    top + height
                };
                let file = self.layout.as_ref().map(|layout| {
                    let (_, _, scale, wrap) = layout.anchor(module);
                    (scale, wrap)
                });
                let fitted = file.map(|(file_scale, file_wrap)| {
                    let block = self.settings.subtitle_styles.blocks.get(module);
                    let scale = block.scale.unwrap_or(file_scale) * 100.0;
                    let wrap = block.wrap_width.unwrap_or(file_wrap) * 100.0;
                    if matches!(module, Module::Dialogue | Module::Npc) {
                        format!("    缩放 {scale:.0}%    换行 {wrap:.0}%")
                    } else {
                        format!("    缩放 {scale:.0}%")
                    }
                });
                format!(
                    "{source} {w}×{h}  位置 {x},{y}  区域 {width}×{height} 像素{}  {}",
                    fitted.unwrap_or_default(),
                    lines.unwrap_or_default()
                )
            }
        };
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
            let block = self.settings.subtitle_styles.blocks.get_mut(module);
            block.position = drag.saved_position;
            block.size = drag.saved_size;
            block.scale = drag.saved_scale;
            block.wrap_width = drag.saved_wrap;
            self.update_readout();
            return true;
        }
        let [_, _, w, h] = self.frame();
        let [view_w, view_h] = self.viewport;
        let [x, y, width, height] = drag.bounds;
        let dx = f64::from(current[0] - drag.start_cursor[0]) * f64::from(view_w) / f64::from(w);
        let dy = f64::from(current[1] - drag.start_cursor[1]) * f64::from(view_h) / f64::from(h);
        if matches!(drag.gesture, Gesture::Move) {
            self.move_to(module, [f64::from(x) + dx, f64::from(y) + dy]);
        } else if self.layout.is_some() {
            self.resize_layout(module, drag, dx, dy);
        } else {
            let resize_width = matches!(drag.gesture, Gesture::Width | Gesture::Both);
            let resize_height = matches!(drag.gesture, Gesture::Height | Gesture::Both);
            let max_width = f64::from((view_w - x).max(1));
            let max_height = f64::from((view_h - y).max(1));
            let width = (f64::from(width) + if resize_width { dx } else { 0.0 })
                .clamp(48.0f64.min(max_width), max_width);
            let height = (f64::from(height) + if resize_height { dy } else { 0.0 })
                .clamp(24.0f64.min(max_height), max_height);
            let block = self.settings.subtitle_styles.blocks.get_mut(module);
            block.position = Some(HudPosition {
                x: f64::from(x) / f64::from(view_w),
                y: f64::from(y) / f64::from(view_h),
            });
            block.size = Some(HudSize {
                width: width / f64::from(view_w),
                height: height / f64::from(view_h),
            });
            self.update_readout();
        }
        self.drag = Some(Drag {
            moved: true,
            ..drag
        });
        true
    }

    /// 布局文件打开时，角上的拖动改整块缩放，右边的拖动改换行宽度。
    ///
    /// 位移先换回 1920×1080 上的像素，再按名义尺寸投影。自由矩形会被清掉，
    /// 否则旧的宽高会继续盖住这次缩放。
    fn resize_layout(&mut self, module: Module, drag: Drag, dx: f64, dy: f64) {
        let Some((file_x, file_y, file_scale, file_wrap)) =
            self.layout.as_ref().map(|layout| layout.anchor(module))
        else {
            return;
        };
        let block = self.settings.subtitle_styles.blocks.get(module);
        let x = block.position.map(|position| position.x).unwrap_or(file_x);
        let y = block.position.map(|position| position.y).unwrap_or(file_y);
        let scale = drag.saved_scale.unwrap_or(file_scale);
        let wrap = drag.saved_wrap.unwrap_or(file_wrap);
        let [view_w, view_h] = self.viewport;
        let fit = (f64::from(view_w) / 1920.0)
            .min(f64::from(view_h) / 1080.0)
            .max(1e-6);
        let nominal = footprint(module, x, y);
        let block = self.settings.subtitle_styles.blocks.get_mut(module);
        match drag.gesture {
            Gesture::Both => {
                block.scale = Some(scale_after_drag(scale, dx / fit, dy / fit, nominal));
                block.size = None;
            }
            Gesture::Width => {
                block.wrap_width = Some(wrap_after_drag(module, nominal.0, scale, wrap, dx / fit));
                block.size = None;
            }
            Gesture::Move | Gesture::Height => {}
        }
        self.update_readout();
    }

    fn paint(&mut self, dc: HDC) {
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
            // 「设计像素（1920×1080）→ 预览画布像素」的比例，和真实 HUD 的
            // `min(视口宽/1920, 视口高/1080)` 同一口径。经典字幕与上游内容都用
            // 它缩放，同一页里各模块的「字相对框有多大」才一致。
            let preview_scale = self.preview_scale();
            let lyrics_mode = self
                .settings
                .subtitle_styles
                .lyrics_mode(self.layout.as_ref());
            for module in self.order() {
                let [x, y, right, bottom] = self.bounds(module);
                let mut panel = self.panel(module);
                panel.set_preview_geometry(
                    [(right - x).max(1), (bottom - y).max(1)],
                    preview_scale,
                    lyrics_mode,
                );
                self.painter.draw(
                    dc,
                    module,
                    [x, y, right - x, bottom - y],
                    panel,
                    &self.settings,
                    self.layout.as_ref(),
                    preview_scale,
                );
            }
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00f6f4ed);
            let font = SelectObject(dc, ui::design_font());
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
            if let Some(module) = self.selected {
                let [left, top, right, bottom] = self.bounds(module);
                for [x, y] in [
                    [right, (top + bottom) / 2],
                    [(left + right) / 2, bottom],
                    [right, bottom],
                ] {
                    FillRect(dc, &rect([x - 3, y - 3, x + 4, y + 4]), selected);
                }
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
                    Module::Npc => w!("NPC 对白"),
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
    // 鼠标坐标是客户区像素，换回设计稿单位再和画布比对。
    [
        ui::unscale((lparam as i16).into()),
        ui::unscale(((lparam >> 16) as i16).into()),
    ]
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
            if let Ok(mut state) = state.try_borrow_mut() {
                let [w, h] = state.canvas;
                // 画布是设计稿单位，位图按屏幕像素建，绘制时用各向异性映射放大，
                // 这样文字和边框都是按目标分辨率画的，不会被位图拉伸糊掉。
                let [dw, dh] = ui::scale_size([w, h]);
                let buffer = unsafe { CreateCompatibleDC(dc) };
                let bitmap = unsafe { CreateCompatibleBitmap(dc, dw, dh) };
                if buffer != 0 && bitmap != 0 {
                    unsafe {
                        let old = SelectObject(buffer, bitmap);
                        SetMapMode(buffer, MM_ANISOTROPIC);
                        SetWindowExtEx(buffer, w, h, std::ptr::null_mut());
                        SetViewportExtEx(buffer, dw, dh, std::ptr::null_mut());
                        state.paint(buffer);
                        BitBlt(dc, 0, 0, dw, dh, buffer, 0, 0, SRCCOPY);
                        SelectObject(buffer, old);
                    }
                } else {
                    state.paint(dc);
                }
                unsafe {
                    if bitmap != 0 {
                        DeleteObject(bitmap);
                    }
                    if buffer != 0 {
                        DeleteDC(buffer);
                    }
                }
            }
            unsafe { EndPaint(hwnd, &painting) };
            return 0;
        }
        WM_LBUTTONDOWN => {
            let cursor = point(lparam);
            let target = state.borrow().target(cursor);
            if let Some((module, gesture)) = target {
                let mut preview = state.borrow_mut();
                let bounds = preview.panel(module).bounds;
                let block = preview.settings.subtitle_styles.blocks.get(module);
                let (saved_position, saved_size, saved_scale, saved_wrap) =
                    (block.position, block.size, block.scale, block.wrap_width);
                preview.selected = Some(module);
                preview.drag = Some(Drag {
                    start_cursor: cursor,
                    bounds,
                    saved_position,
                    saved_size,
                    saved_scale,
                    saved_wrap,
                    gesture,
                    moved: false,
                });
                preview.update_readout();
                drop(preview);
                unsafe {
                    SetFocus(hwnd);
                    SetCapture(hwnd);
                }
                // 拖动中：改高度/缩放/换行时文字确实要重排，但每个鼠标事件都
                // 重排一次会把拖动卡成幻灯片——按固定间隔重排，松手再排一次。
                state.borrow_mut().painter.begin_drag();
                redraw(hwnd);
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            let mut state = state.borrow_mut();
            let cursor = point(lparam);
            let gesture = state
                .drag
                .map(|drag| drag.gesture)
                .or_else(|| state.target(cursor).map(|(_, gesture)| gesture));
            unsafe {
                SetCursor(LoadCursorW(0, gesture.map_or(IDC_ARROW, Gesture::cursor)));
            }
            if state.move_drag(cursor) {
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
                // 松手：下一次绘制一定要重排到最终状态。
                state.borrow_mut().painter.end_drag();
                unsafe { ReleaseCapture() };
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            let mut state = state.borrow_mut();
            state.drag = None;
            state.painter.end_drag();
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
