use std::sync::Arc;

use super::{
    alpha::{InlineLine, PresentStatus, Surface, LEFT, MIDDLE, NO_TRIM, RIGHT, SINGLE, WRAP},
    gpu, lyrics_view, record, CaptionNumbers, Display, Hud, LiveControls, Settings,
};
use crate::{
    caption_layout,
    hotkey::{KeyPress, Modifiers},
    hud_layout::{
        compose_panels_with_subtitles, preview_design_width, upstream_preview_scale, HudLayout,
        HudPanel, Module, PanelContent,
    },
    hud_motion::{self, Reveal},
    police_feed::{complete_rows, FeedEntry},
    police_status::upstream::{
        self, Align, Color, Element, Frame, Input, Metrics, Painter, Rect, ShadowTap, Stroke,
        TextRun, VAlign, Weight,
    },
    police_status::{
        card_review_window,
        display_model::{
            self, BlockKind, DisplayCard, DisplayLine, DisplayPerson, DisplaySpan, DisplayTime, Tone,
        },
        lifecycle::AGE_COLUMN_EM,
        render_policy::{self, RedrawReasons, RenderOutcome},
    },
    present_policy::{DeviceFault, RebuildDecision, RebuildLimiter},
    radio::{Caption, Channel},
    runtime_status::{HudStatus, Report},
    settings::ModuleStyleKey,
    ui_motion, Channels, PoliceCardStyle, PoliceFeedMode, Result,
};
use std::{
    ffi::c_void,
    fs,
    mem::zeroed,
    path::Path,
    process::Command,
    ptr::null,
    rc::Rc,
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{ClientToScreen, HDC},
        System::Threading::{
            CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("HearClearCaptionOverlay");
const WHITE: [u8; 3] = Module::Dialogue.default_inks()[1];
const ORIGINAL: [u8; 3] = [208, 212, 215];
/// 警频说话人标签的默认色（与设置页「标题/标签」的默认值一致）。
const POLICE_LABEL_RGB: [u8; 3] = Module::PoliceRadio.default_inks()[0];
/// 旧行（被新播报顶下去的那些）的固定亮度：明显比最新一条暗，但还要看得清。
const OLD_ROW_ALPHA: u8 = 200;
/// 竖线与说话人标签之间的空隙（像素）。
const BAR_GAP: i32 = 7;
/// 旧行的标签与正文统一走灰色，不再按角色各自染色。
const OLD_ROW_LABEL_RGB: [u8; 3] = [176, 180, 186];
const OLD_ROW_BODY_RGB: [u8; 3] = [206, 208, 212];
const POLICE_SCROLL_DURATION: Duration = Duration::from_millis(260);
/// 警频切句：旧句退场，然后新句进入（跨身份 / 同身份两档）。
/// 时长略放长并配缓动，避免 60ms 线性淡出看起来像突然闪一下。
const RADIO_EXIT: Duration = Duration::from_millis(80);
const RADIO_ENTER_CROSS: Duration = Duration::from_millis(160);
/// 切句时旧画面淡到的最低亮度：两段动画重叠，切换不黑屏。
const RADIO_FADE_FLOOR: u8 = 89;
const RADIO_ENTER_SAME: Duration = Duration::from_millis(140);
/// 跨身份进入：标签从下方 6px 浮上来；正文从左侧 7px 滑入。
const RADIO_LABEL_RISE: i32 = 6;
const RADIO_BODY_SLIDE_CROSS: i32 = 7;
/// 同身份进入：标签留在原地，只有正文从左侧 5px 滑入。
const RADIO_BODY_SLIDE_SAME: i32 = 5;

/// 上一次真正提交给分层窗口的上游画面。上游状态机每帧都会重建绘制指令，
/// 内容完全一致时跳过整块重画与 `UpdateLayeredWindow`，静态挂屏不再 60fps 空转。
#[derive(PartialEq)]
struct UpstreamPaintCache {
    elements: Vec<Element>,
    bounds: Rect,
    origin: [i32; 2],
    size: [i32; 2],
    scale: f32,
    font_family: String,
    latin_split: bool,
    letter_spacing: i32,
}

impl UpstreamPaintCache {
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        elements: &[Element],
        bounds: Rect,
        origin: [i32; 2],
        size: [i32; 2],
        scale: f32,
        font_family: &str,
        latin_split: bool,
        letter_spacing: i32,
    ) -> bool {
        self.elements.as_slice() == elements
            && self.bounds == bounds
            && self.origin == origin
            && self.size == size
            && self.scale == scale
            && self.font_family == font_family
            && self.latin_split == latin_split
            && self.letter_spacing == letter_spacing
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        elements: Vec<Element>,
        bounds: Rect,
        origin: [i32; 2],
        size: [i32; 2],
        scale: f32,
        font_family: &str,
        latin_split: bool,
        letter_spacing: i32,
    ) -> Self {
        Self {
            elements,
            bounds,
            origin,
            size,
            scale,
            font_family: font_family.to_owned(),
            latin_split,
            letter_spacing,
        }
    }
}

struct CaptionWindow {
    hwnd: HWND,
    /// 创建窗口用的模块句柄：窗口句柄失效时用它重建窗口。
    module: HMODULE,
    surface: Option<Surface>,
    caption: Option<Caption>,
    /// 聊天式历史旧句，最近的在前（`[0]` 紧挨当前句上方）。
    companions: Vec<Caption>,
    /// 附近其他对话组（每组最新一句，次行显示）。
    secondary: Vec<Caption>,
    /// 每行对应的说话人编号（显示成「路人¹：」）。
    numbers: CaptionNumbers,
    /// 对话每句第一次出现的时刻（identity → 时刻）：新句淡入，同句更新不重播。
    dialogue_since: Vec<(u64, Instant)>,
    /// 对话句亮度过渡：key -> (开始时刻, 起始亮度, 目标亮度)。当前句变上一句、
    /// 正在说变说完时从亮平滑压暗（反之平滑点亮）。
    dialogue_tone: Vec<(u64, Instant, u8, u8)>,
    /// 上一帧每句的目标亮度，用来判断亮度目标何时发生变化。
    dialogue_last_tone: Vec<(u64, u8)>,
    /// 上一帧每句的目标顶部位置（对话栈重排时做平滑滑动）。
    dialogue_top: Vec<(u64, i32)>,
    /// 正在进行的位移动画：key -> (开始时刻, 起始 top, 目标 top)。
    dialogue_slide: Vec<(u64, Instant, i32, i32)>,
    /// 因高度裁掉/被顶掉而淡出的旧块幽灵：key、内容、上一帧位置与起始亮度。
    dialogue_ghosts: Vec<DialogueGhost>,
    /// 上一帧实际画出的对话块，用来在块消失时生成淡出幽灵。
    dialogue_last_blocks: Vec<DialogueSeen>,
    /// 纯淡出尾帧：输入消失后保留上一帧内容和面板，淡出结束再隐藏。
    dialogue_exit: Option<DialogueExit>,
    police_broadcasts: Vec<FeedEntry>,
    broadcast_slide: Option<BroadcastSlide>,
    /// 警频切句的分层过渡：退场锁旧句，到点原子换新句。
    radio_switch: Option<RadioSwitch>,
    /// 警频面板的展开/收起阶段动效（点 → 竖线 → 横向）。
    panel_motion: Option<PanelMotion>,
    /// 收起期间保留的最后一帧，收完之前继续画它。
    panel_collapse: Option<PanelCollapse>,
    /// 这一帧交给 `render_content` 的面板裁切（比例 + 是否贴右边缘）。
    reveal: Option<(Reveal, bool)>,
    /// 上一帧真正画出来的警频行（切句退场时锁住整屏旧内容）。
    last_shown: Vec<FeedEntry>,
    broadcast_heights: Vec<i32>,
    broadcast_parts: Vec<(String, usize)>,
    broadcast_pages: Vec<usize>,
    broadcast_paginated: bool,
    card: Option<Arc<DisplayCard>>,
    card_since: Option<Instant>,
    /// 整卡第一次出现的时刻（需求 §8：首次出现 → 整卡淡入）。
    card_first_shown: Option<Instant>,
    /// 上一帧画过的行（指纹、文字、纵坐标）。事实被删除时用它在原位淡出。
    last_rows: Vec<(u64, String, i32)>,
    /// 成功上屏（Presented）的序号；只有真正提交画面才递增（L19）。
    card_present_seq: u64,
    /// 正在淡出的已删除行（文字、纵坐标、出现时刻）。
    ghost_rows: Vec<(String, i32, Instant)>,
    /// 每个文字片段指纹第一次出现的时刻；用于局部淡入/高亮，卡片清空时一并清掉。
    line_since: std::collections::HashMap<u64, Instant>,
    /// 上一帧目标的卡片高度，以及高度开始变化时的「原高度 + 时刻」。
    card_height: Option<i32>,
    /// 上一帧测出来的目标高度（内容变多变少时会变）。
    card_target: Option<i32>,
    card_size_from: Option<(i32, Instant)>,
    card_page: usize,
    card_pages: usize,
    /// 当前这一页从什么时候开始显示：每 6 秒轮换到下一页。
    card_rotate_since: Option<Instant>,
    /// 刚提交的页数变了：下一帧要再画一次，把页码点和轮换倒计时补上。
    card_pages_pending: bool,
    /// 上一帧有没有超宽单行在走马灯滚动：滚动期间卡片要持续重画。
    card_ticker_active: bool,
    /// 上一次画出来的底部动态提示（轮换倒计时 / 收起倒计时）的秒数：
    /// 秒数变了就强制重画，倒计时才会一秒一跳。
    card_footer_key: (Option<u32>, Option<u32>),
    /// 卡片输入消失后，退出淡出动画的起始时刻。
    card_exit_started: Option<Instant>,
    /// 这一版卡片到货的时刻。用来判断"卡片说的下一次时间变化"是不是已经到了
    /// （音频时钟与渲染时钟不直接相减，只比时长，方案 V4 §04.4）。
    card_arrived: Option<Instant>,
    /// 已经为哪一版模型（built_at）做过"到点强制重画"，同一旧模型只强制
    /// 一次，避免模型没到时每拍重复重画（issue 06）。
    card_temporal_fired: Option<f64>,
    /// 动画终态帧的待提交状态：上一帧上屏时动画没结束，动画走完后还要再提交一帧。
    animation_settlement: render_policy::AnimationSettlement,
    panel: Option<HudPanel>,
    visible: bool,
    /// 上游 Veyra 状态卡状态机（与常驻文字卡互斥使用）。
    upstream: upstream::Engine,
    upstream_mode: bool,
    upstream_epoch: Option<Instant>,
    /// 上游 Veyra 警频字幕条状态机（整套上游外观时与动态状态卡一起启用）。
    upstream_captions: upstream::CaptionEngine,
    upstream_caption_mode: bool,
    upstream_caption_epoch: Option<Instant>,
    /// 警频字幕条是否贴面板右边缘展开；退场期间沿用上一帧方向。
    upstream_caption_right: bool,
    /// 警频字幕条放在下半区时贴面板底边向上展开。
    upstream_caption_below: bool,
    /// 状态卡放在右半边时靠右对齐；右下/下半区时镜像排布。
    upstream_status_right: bool,
    upstream_status_mirrored: bool,
    /// 上游状态卡最近一帧的排版结果（设计像素高度 + 是否有卡/通报在屏），
    /// 字幕条据此叠在整叠内容下方并留 8px 间隔。
    upstream_stack: Option<(f32, bool, [i32; 2])>,
    /// 上一帧是否有上游警频字幕输入（只影响状态卡静息透明度，提前一帧传入）。
    upstream_caption_hint: bool,
    /// 上游状态卡 / 警频字幕条上次提交的画面缓存。
    upstream_paint: Option<UpstreamPaintCache>,
    upstream_caption_paint: Option<UpstreamPaintCache>,
    /// 本窗口的 GPU 设备（共享设备句柄）；`None` 表示使用 GDI（`HEARCLEAR_RENDER=gdi`、
    /// GPU 初始化失败或本窗口已运行时回退）。
    gpu: Option<Rc<gpu::GpuDevice>>,
    /// 本窗口的 GPU 表面启用持久后台位图（歌词窗口逐行脏区重画）。
    retained_gpu: bool,
    /// 上一次提交没有真正上屏（延后或失败）：下一帧必须重试，不能命中跳过缓存。
    present_retry: bool,
    /// 本帧是否真正提交成功（帧调度相位用）。
    frame_presented: bool,
    /// 本帧提交被延后（`WAS_STILL_DRAWING`）：下一帧尽快重试。
    frame_deferred: bool,
    /// 设备丢失（可恢复）：请求上层重建共享设备与各窗口交换链。
    gpu_rebuild_requested: bool,
    /// 待写入日志的渲染状态说明（回退 GDI 时由 `Window::run` 落盘）。
    render_note: Option<String>,
}

#[derive(Clone)]
struct DialogueExit {
    started: Instant,
    caption: Option<Caption>,
    secondary: Vec<Caption>,
    companions: Vec<Caption>,
    numbers: CaptionNumbers,
    panel: HudPanel,
}

#[derive(Clone, Copy)]
struct BroadcastSlide {
    started: Instant,
    /// A departed line keeps this much space, then the rows above settle into it.
    leave: Option<(usize, i32)>,
}

/// 一次警频切句的分层过渡：旧句退场结束后原子换成新句，新句再进入。
#[derive(Clone)]
struct RadioSwitch {
    started: Instant,
    /// 退场阶段整屏锁住的旧行（第 0 行是旧句，排版与容器高度都按它量）；
    /// `None` 表示面板上还没有旧内容（第一句）。
    leaving: Option<Vec<FeedEntry>>,
    /// 切句前各行的实际高度：入场动画要按它算出每行原来在哪，
    /// 少了这份就只剩第一帧有偏移，看起来像硬跳。
    leaving_heights: Vec<i32>,
    /// 退场结束后接替的新句。快速连播时只把这一句换成最新的，不提交中间句。
    incoming: FeedEntry,
}

/// 警频某一行这一帧的进入/退出状态。
#[derive(Clone, Copy)]
struct RadioFrame {
    label_opacity: u8,
    body_opacity: u8,
    /// 标签水平偏移（像素），旧行退位时与正文一起斜着滑。
    label_dx: i32,
    /// 标签向下偏移（像素），跨身份进入时从下方浮上来。
    label_dy: i32,
    /// 正文向右偏移（像素），切句时从左侧滑入。
    body_dx: i32,
    /// 正文向下偏移（像素），旧行退位时整体往下挪一点。
    body_dy: i32,
}

impl RadioFrame {
    fn full() -> Self {
        Self {
            label_opacity: 255,
            body_opacity: 255,
            label_dx: 0,
            label_dy: 0,
            body_dx: 0,
            body_dy: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct PanelMotion {
    started: Instant,
    expanding: bool,
    anchor_right: bool,
}

/// 面板收起期间保留的最后一帧：收完之前继续画它，不提前清空。
#[derive(Clone)]
struct PanelCollapse {
    rows: Vec<FeedEntry>,
    panel: HudPanel,
}

type PanelLayout = [Option<HudPanel>; Module::ALL.len()];

#[derive(PartialEq, Eq)]
struct LayoutInputs {
    viewport: [i32; 4],
    visible: [bool; Module::ALL.len()],
    /// 原生剧情字幕在屏行数（多行时下方避让带变高）。
    native_subtitles: u8,
}

/// 建立一个覆盖层窗口：GPU 路径用 DirectComposition 交换链呈现，窗口不能是
/// UpdateLayeredWindow 的分层窗口，改用 WS_EX_NOREDIRECTIONBITMAP；
/// click-through / topmost / 透明 / 不抢焦点属性保持。
fn create_overlay_window(module: HMODULE, gpu: bool) -> Result<HWND> {
    let ex_style = if gpu {
        WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TRANSPARENT
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_TOPMOST
    } else {
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST
    };
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            CLASS,
            w!("HearClear 字幕"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            0,
            0,
            module,
            null::<c_void>(),
        )
    };
    if hwnd == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(hwnd)
}

impl CaptionWindow {
    fn create(module: HMODULE, gpu: Option<Rc<gpu::GpuDevice>>) -> Result<Self> {
        let hwnd = create_overlay_window(module, gpu.is_some())?;
        Ok(Self {
            hwnd,
            module,
            surface: None,
            caption: None,
            companions: Vec::new(),
            secondary: Vec::new(),
            numbers: CaptionNumbers::default(),
            dialogue_since: Vec::new(),
            dialogue_tone: Vec::new(),
            dialogue_last_tone: Vec::new(),
            dialogue_top: Vec::new(),
            dialogue_slide: Vec::new(),
            dialogue_ghosts: Vec::new(),
            dialogue_last_blocks: Vec::new(),
            dialogue_exit: None,
            police_broadcasts: Vec::new(),
            broadcast_slide: None,
            radio_switch: None,
            panel_motion: None,
            panel_collapse: None,
            reveal: None,
            last_shown: Vec::new(),
            broadcast_heights: Vec::new(),
            broadcast_parts: Vec::new(),
            broadcast_pages: Vec::new(),
            broadcast_paginated: false,
            card: None,
            card_since: None,
            card_first_shown: None,
            last_rows: Vec::new(),
            card_present_seq: 0,
            ghost_rows: Vec::new(),
            line_since: std::collections::HashMap::new(),
            card_height: None,
            card_target: None,
            card_size_from: None,
            card_page: 0,
            card_pages: 1,
            card_rotate_since: None,
            card_pages_pending: false,
            card_ticker_active: false,
            card_footer_key: (None, None),
            card_exit_started: None,
            card_arrived: None,
            card_temporal_fired: None,
            animation_settlement: render_policy::AnimationSettlement::default(),
            panel: None,
            visible: false,
            upstream: upstream::Engine::default(),
            upstream_mode: false,
            upstream_epoch: None,
            upstream_captions: upstream::CaptionEngine::default(),
            upstream_caption_mode: false,
            upstream_caption_epoch: None,
            upstream_caption_right: false,
            upstream_caption_below: false,
            upstream_status_right: false,
            upstream_status_mirrored: false,
            upstream_stack: None,
            upstream_caption_hint: false,
            upstream_paint: None,
            upstream_caption_paint: None,
            gpu,
            retained_gpu: false,
            present_retry: false,
            frame_presented: false,
            frame_deferred: false,
            gpu_rebuild_requested: false,
            render_note: None,
        })
    }

    /// 创建画布：优先 GPU 交换链，失败或已回退时走现有 GDI 表面。
    fn new_surface(&mut self, width: i32, height: i32) -> Result<Surface> {
        if let Some(device) = self.gpu.clone() {
            match Surface::new_gpu(self.hwnd, width, height, device) {
                Ok(surface) => {
                    let mut surface = surface;
                    if self.retained_gpu {
                        surface.enable_retained();
                    }
                    return Ok(surface);
                }
                Err(error) => {
                    self.fallback_to_gdi(&format!("GPU surface creation failed: {error}"));
                }
            }
        }
        let mut surface = Surface::new(width, height)?;
        if self.retained_gpu {
            surface.enable_retained();
        }
        Ok(surface)
    }

    /// 运行时 GPU 失败：丢弃 GPU 后端，把窗口切回分层窗口并用 GDI 重画下一帧。
    /// 现有 DIB 画布与测量缓存仍在，切回后不需要重建字体缓存。
    fn fallback_to_gdi(&mut self, reason: &str) {
        let was_gpu = self.gpu.is_some() || self.surface.as_ref().is_some_and(Surface::is_gpu);
        self.gpu = None;
        if let Some(surface) = self.surface.as_mut() {
            surface.disable_gpu();
        }
        if was_gpu {
            // 去掉 NOREDIRECTIONBITMAP 并加回 WS_EX_LAYERED，后续呈现走 UpdateLayeredWindow。
            unsafe {
                let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
                let next = (style & !(WS_EX_NOREDIRECTIONBITMAP as isize)) | WS_EX_LAYERED as isize;
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next);
                // 让新扩展样式立即生效（UpdateLayeredWindow 需要窗口已是 WS_EX_LAYERED）。
                let _ = SetWindowPos(
                    self.hwnd,
                    0,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        if self.visible {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.visible = false;
        }
        self.panel = None;
        self.upstream_paint = None;
        self.upstream_caption_paint = None;
        self.present_retry = false;
        self.gpu_rebuild_requested = false;
        self.render_note = Some(format!(
            "HearClear GPU renderer unavailable ({reason}); switched to GDI fallback"
        ));
    }

    /// 进入任意绘制入口前检查 GPU 后端状态。
    ///
    /// 致命错误立即统一回退到 GDI；设备丢失（可恢复）只标记「需要重建」，
    /// 由 `Window` 统一重建共享设备与各窗口交换链（见 `Window::handle_gpu_faults`）。
    fn heal_gpu(&mut self) {
        match self.surface.as_ref().and_then(Surface::gpu_fault) {
            Some(DeviceFault::Fatal) => self.fallback_to_gdi("device or present error"),
            Some(DeviceFault::Recoverable) => {
                self.gpu_rebuild_requested = true;
            }
            None => {}
        }
    }

    /// 重建共享设备时清理本窗口的旧 GPU 表面与绘制缓存。
    fn reset_gpu_surface(&mut self) {
        // 丢弃旧 Surface 会连带释放交换链、D2D 位图与 DirectComposition 视觉树。
        self.surface = None;
        self.panel = None;
        self.upstream_paint = None;
        self.upstream_caption_paint = None;
        self.present_retry = true;
        self.gpu_rebuild_requested = false;
        self.frame_presented = false;
        self.frame_deferred = false;
    }

    /// 覆盖层窗口句柄是否仍然有效。
    fn window_valid(&self) -> bool {
        unsafe { IsWindow(self.hwnd) != 0 }
    }

    /// 窗口句柄失效时重建窗口与 GPU 表面（交换链与视觉树都绑定在旧句柄上）。
    fn recreate_window(&mut self) -> bool {
        unsafe { DestroyWindow(self.hwnd) };
        match create_overlay_window(self.module, self.gpu.is_some()) {
            Ok(hwnd) => {
                self.hwnd = hwnd;
                self.surface = None;
                self.panel = None;
                self.upstream_paint = None;
                self.upstream_caption_paint = None;
                self.present_retry = true;
                self.visible = false;
                true
            }
            Err(_) => false,
        }
    }

    /// 让本窗口下一帧整块重画（游戏窗口被重建、位置/尺寸变化后用）。
    fn invalidate_paint(&mut self) {
        self.panel = None;
        self.upstream_paint = None;
        self.upstream_caption_paint = None;
        self.present_retry = true;
    }

    /// 本窗口是否还有时间驱动的动画在跑（切句、展开收起、退出淡出）。
    fn window_animation_active(&self) -> bool {
        self.broadcast_slide.is_some()
            || self.radio_switch.is_some()
            || self.panel_motion.is_some()
            || self.panel_collapse.is_some()
            || self.card_exit_started.is_some()
            || self.dialogue_exit.is_some()
            || self
                .dialogue_since
                .iter()
                .any(|(_, started)| started.elapsed() < DIALOGUE_FADE_IN)
            || self
                .dialogue_tone
                .iter()
                .any(|(_, started, _, _)| started.elapsed() < DIALOGUE_TONE_DURATION)
            || self
                .dialogue_slide
                .iter()
                .any(|(_, started, ..)| started.elapsed() < DIALOGUE_SLIDE_DURATION)
            || !self.dialogue_ghosts.is_empty()
    }

    fn render(
        &mut self,
        panel: Option<HudPanel>,
        font_family: &str,
        dirty: bool,
        draw: impl FnOnce(&mut Surface, HudPanel),
    ) {
        self.render_content(panel, font_family, dirty, |_, panel| panel.bounds[3], draw);
    }

    /// 画一帧，返回这次绘制到底发生了什么（方案 V4 §04.2 / E01 / E02）。
    ///
    /// - `Skipped`：命中缓存，这帧没画。上一帧快照必须原样保留。
    /// - `Presented`：新画面提交成功。只有这时才允许更新绘制快照。
    /// - `Hidden`：窗口不可见，视觉状态要清干净。
    /// - `Failed`：画失败，上一次成功状态要留着，下一帧重试。
    fn render_content(
        &mut self,
        panel: Option<HudPanel>,
        font_family: &str,
        dirty: bool,
        measure: impl FnOnce(&mut Surface, HudPanel) -> i32,
        draw: impl FnOnce(&mut Surface, HudPanel),
    ) -> RenderOutcome {
        // GPU 后端上一帧报错：先切回 GDI 并清掉绘制快照，保证下面不会命中旧的跳过缓存。
        self.heal_gpu();
        // 面板展开/收起的裁切只作用于这一帧；提前取走，命中缓存或隐藏时也不残留。
        let reveal = self.reveal.take();
        let Some(panel) =
            panel.filter(|panel| panel.paint.prefix.opacity != 0 || panel.paint.body.opacity != 0)
        else {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return RenderOutcome::Hidden;
        };
        if self.panel == Some(panel)
            && self.visible
            && !dirty
            && !self.present_retry
            && self
                .surface
                .as_ref()
                .is_some_and(|surface| surface.font_family() == font_family)
        {
            return RenderOutcome::Skipped;
        }
        let width = panel.bounds[2];
        if self.surface.is_none() {
            let Ok(surface) = self.new_surface(width, 1) else {
                return RenderOutcome::Failed;
            };
            self.surface = Some(surface);
        } else if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.size()[0] != width)
        {
            let Some(surface) = self.surface.as_mut() else {
                return RenderOutcome::Failed;
            };
            if surface.resize(width, 1).is_err() {
                return RenderOutcome::Failed;
            }
        }
        let Some(surface) = &mut self.surface else {
            return RenderOutcome::Failed;
        };
        surface.set_font_family(font_family);
        surface.set_latin_split(true);
        surface.set_letter_spacing(panel.letter_spacing);
        let mut fitted = panel;
        let layout_started = Instant::now();
        fitted.fit_content(measure(surface, panel));
        super::frame_timing::record_since(super::frame_timing::LAYOUT, layout_started);
        let [x, y, width, height] = fitted.bounds;
        let resized = match self.surface.as_mut() {
            Some(surface) if surface.size() == [width, height] => true,
            Some(surface) => surface.resize(width, height).is_ok(),
            None => false,
        };
        if !resized {
            return RenderOutcome::Failed;
        }
        if let Some(surface) = &mut self.surface {
            // 经典字幕/歌词/静态警情卡走这里：排版、绘制、上屏三段都计入帧耗时
            // 统计（以前只有 upstream 路径打点，trace 里的 hud.frame_timing 恒为 0）。
            let paint_started = Instant::now();
            surface.set_font_family(font_family);
            surface.set_latin_split(true);
            surface.set_letter_spacing(fitted.letter_spacing);
            surface.clear();
            let reveal_clip = reveal.map(|(spec, anchor_right)| {
                hud_motion::reveal_rect(surface.size(), spec, anchor_right)
            });
            if surface.is_gpu() {
                // GPU 路径不能像 DIB 那样画完后清零裁剪区外像素：绘制前就把裁剪交给后端，
                // 所有图元与文字自动与此区域取交。
                surface.set_output_clip(reveal_clip);
            }
            draw(surface, fitted);
            if let Some(clip) = reveal_clip {
                if !surface.is_gpu() {
                    surface.clip_to(clip);
                }
            }
            super::frame_timing::record_since(super::frame_timing::PAINT, paint_started);
            let present_started = Instant::now();
            let status = surface.present(self.hwnd, x, y);
            super::frame_timing::record_since(super::frame_timing::PRESENT, present_started);
            match status {
                PresentStatus::Presented => {
                    self.present_retry = false;
                    self.frame_presented = true;
                    if !self.visible {
                        // 恢复可见：SW_SHOWNOACTIVATE 与 SW_SHOWNA 同值，不抢焦点。
                        unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                    }
                    self.panel = Some(panel);
                    self.visible = true;
                    return RenderOutcome::Presented;
                }
                PresentStatus::Deferred => {
                    // 本帧没提交（队列里还有上一帧）：不算失败，但必须下一帧重试。
                    self.frame_deferred = true;
                    self.present_retry = true;
                }
                PresentStatus::Failed => {
                    self.present_retry = true;
                }
            }
        }
        RenderOutcome::Failed
    }

    #[allow(clippy::too_many_arguments)]
    fn caption(
        &mut self,
        caption: Option<Caption>,
        secondary: Vec<Caption>,
        companions: Vec<Caption>,
        numbers: CaptionNumbers,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        kind: Module,
        animate: bool,
        now: Instant,
    ) {
        let was_upstream = self.upstream_caption_mode;
        if was_upstream {
            self.leave_upstream_captions();
        }
        let incoming = caption.is_some() || !companions.is_empty() || !secondary.is_empty();
        let changed = self.caption != caption
            || self.companions != companions
            || self.secondary != secondary
            || self.numbers != numbers
            || !self.police_broadcasts.is_empty()
            || was_upstream;
        self.police_broadcasts.clear();
        self.broadcast_slide = None;
        self.radio_switch = None;
        self.panel_motion = None;
        self.panel_collapse = None;
        self.last_shown.clear();
        let panel = panel.filter(|_| incoming);
        // 警频单条播报有自己的切句/展开动效，这里只给对话类做淡入淡出。
        let dialogue = kind != Module::PoliceRadio;

        // 输入刚消失：保留上一帧内容和面板做 120ms 淡出；关闭动效时直接收。
        if !incoming && dialogue && animate && self.dialogue_exit.is_none() {
            if let Some(last_panel) = self.panel {
                if self.caption.is_some()
                    || !self.secondary.is_empty()
                    || !self.companions.is_empty()
                {
                    self.dialogue_exit = Some(DialogueExit {
                        started: now,
                        caption: self.caption.clone(),
                        secondary: self.secondary.clone(),
                        companions: self.companions.clone(),
                        numbers: self.numbers.clone(),
                        panel: last_panel,
                    });
                }
            }
        }
        if !incoming {
            let fade = self.dialogue_exit.as_ref().and_then(|exit| {
                let elapsed = now.saturating_duration_since(exit.started);
                (dialogue && animate && elapsed < DIALOGUE_FADE_OUT).then(|| {
                    let level = ui_motion::fade_out(
                        elapsed.as_secs_f32() / DIALOGUE_FADE_OUT.as_secs_f32(),
                    );
                    (exit.clone(), ui_motion::alpha(level))
                })
            });
            if let Some((exit, scale)) = fade {
                let draw_panel = exit.panel;
                self.render_content(
                    Some(exit.panel),
                    font_family,
                    true,
                    |surface, style| {
                        if kind == Module::PoliceRadio {
                            return exit.caption.as_ref().map_or(0, |caption| {
                                let edge = caption_edge(style.font_size);
                                BroadcastRow::measure(surface, caption, display, style).height()
                                    + edge
                                    + style.top_inset.unwrap_or(edge).max(3)
                            });
                        }
                        let blocks = dialogue_blocks(
                            surface,
                            style,
                            exit.caption.as_ref(),
                            &exit.secondary,
                            &exit.companions,
                            &exit.numbers,
                            display,
                            kind,
                            &DialogueFade::none(),
                        );
                        if blocks.is_empty() {
                            return 0;
                        }
                        let edge = caption_edge(style.font_size);
                        dialogue_stack_height(&blocks, edge)
                            + edge
                            + style.top_inset.unwrap_or(edge).max(3)
                    },
                    |surface, _style| {
                        let style = draw_panel;
                        if kind == Module::PoliceRadio {
                            if let Some(caption) = exit.caption.as_ref() {
                                draw_caption(surface, style, caption, display, kind);
                            }
                            return;
                        }
                        let blocks = dialogue_blocks(
                            surface,
                            style,
                            exit.caption.as_ref(),
                            &exit.secondary,
                            &exit.companions,
                            &exit.numbers,
                            display,
                            kind,
                            &DialogueFade::none(),
                        );
                        draw_dialogue_stack(surface, style, &blocks, scale, None);
                    },
                );
                return;
            }
            // 淡出完成（或本来就没有上一帧内容）：清干净再隐藏。
            let had_exit = self.dialogue_exit.take().is_some();
            let had_content =
                self.caption.is_some() || !self.secondary.is_empty() || !self.companions.is_empty();
            self.caption = None;
            self.secondary.clear();
            self.companions.clear();
            self.numbers = CaptionNumbers::default();
            self.dialogue_since.clear();
            self.dialogue_tone.clear();
            self.dialogue_last_tone.clear();
            self.dialogue_top.clear();
            self.dialogue_slide.clear();
            self.dialogue_ghosts.clear();
            self.dialogue_last_blocks.clear();
            if kind == Module::Npc {
                reset_npc_display_stats();
            }
            if had_exit || had_content || self.visible {
                self.render_content(None, font_family, true, |_, _| 0, |_, _| {});
            }
            return;
        }
        self.dialogue_exit = None;

        // 每句第一次出现时登记时刻；同句原地更新（预测纠正、重复命中）沿用旧时刻，
        // 不会重新淡入，所以快句连发也不会一帧闪一下。
        let mut since = self.dialogue_since.clone();
        if !animate || !dialogue {
            since.clear();
        } else {
            let mut live: Vec<u64> = Vec::new();
            for entry in caption
                .iter()
                .chain(secondary.iter())
                .chain(companions.iter())
            {
                let key = dialogue_key(entry);
                live.push(key);
                if !since.iter().any(|(known, _)| *known == key) {
                    since.push((key, now));
                }
            }
            since.retain(|(key, _)| live.contains(key));
        }
        // 亮度目标变化时开始一段平滑过渡：当前句被顶成上一句、或正在说的行
        // 变成「说完」时亮度从旧目标平滑降到新目标（反向同理）。
        let mut targets: Vec<(u64, u8)> = Vec::new();
        if animate && dialogue {
            if let Some(entry) = caption.as_ref() {
                targets.push((dialogue_key(entry), 255));
            }
            for (index, entry) in companions.iter().enumerate() {
                let active = numbers.companions_active.get(index).copied().unwrap_or(false);
                let target = if active {
                    255
                } else if kind == Module::Npc {
                    DIM_ALPHA
                } else {
                    caption_layout::history_alpha()
                };
                targets.push((dialogue_key(entry), target));
            }
            for (index, entry) in secondary.iter().enumerate() {
                let active = numbers.secondary_active.get(index).copied().unwrap_or(true);
                targets.push((dialogue_key(entry), if active { 255 } else { DIM_ALPHA }));
            }
        }
        let mut tones: Vec<(u64, Instant, u8, u8)> = Vec::new();
        if animate && dialogue {
            for (key, target) in &targets {
                let existing = self
                    .dialogue_tone
                    .iter()
                    .find(|(known, ..)| known == key)
                    .copied();
                let old = self
                    .dialogue_last_tone
                    .iter()
                    .find(|(known, _)| known == key)
                    .map(|(_, tone)| *tone);
                let Some(old) = old else {
                    continue;
                };
                let live = existing.filter(|(_, started, ..)| {
                    now.saturating_duration_since(*started) < DIALOGUE_TONE_DURATION
                });
                if old == *target {
                    if let Some(record) = live {
                        tones.push(record);
                    }
                } else {
                    let from = live.map_or(old, |record| blend_tone(record, now));
                    tones.push((*key, now, from, *target));
                }
            }
            self.dialogue_last_tone = targets;
        } else {
            self.dialogue_last_tone.clear();
        }
        self.dialogue_tone = tones;

        let tone_since = self.dialogue_tone.clone();
        let fade = DialogueFade {
            since: &since,
            tone_since: &tone_since,
            now,
            animate: animate && dialogue,
        };
        let animating = animate
            && dialogue
            && (since
                .iter()
                .any(|(_, started)| now.saturating_duration_since(*started) < DIALOGUE_FADE_IN)
                || self.dialogue_tone.iter().any(|(_, started, ..)| {
                    now.saturating_duration_since(*started) < DIALOGUE_TONE_DURATION
                })
                || self
                    .dialogue_slide
                    .iter()
                    .any(|(_, started, ..)| now.saturating_duration_since(*started) < DIALOGUE_SLIDE_DURATION)
                || !self.dialogue_ghosts.is_empty());
        let draw_panel = panel;
        let pose_prev = self.dialogue_top.clone();
        let pose_prev_blocks = self.dialogue_last_blocks.clone();
        let pose_slides = std::cell::RefCell::new(self.dialogue_slide.clone());
        let pose_new = std::cell::RefCell::new(Vec::<(u64, i32)>::new());
        let pose_ghosts = std::cell::RefCell::new(self.dialogue_ghosts.clone());
        let pose_blocks_new = std::cell::RefCell::new(Vec::new());
        let pose_now = now;
        let pose_animate = animate && dialogue;
        let pose_drawn = std::cell::Cell::new(false);
        self.render_content(
            panel,
            font_family,
            changed || modified || animating || self.dialogue_slide.iter().any(|(_, started, ..)| {
                now.saturating_duration_since(*started) < DIALOGUE_SLIDE_DURATION
            }),
            |surface, style| {
                if kind == Module::PoliceRadio {
                    return caption.as_ref().map_or(0, |caption| {
                        let edge = caption_edge(style.font_size);
                        BroadcastRow::measure(surface, caption, display, style).height()
                            + edge
                            + style.top_inset.unwrap_or(edge).max(3)
                    });
                }
                let blocks = dialogue_blocks(
                    surface,
                    style,
                    caption.as_ref(),
                    &secondary,
                    &companions,
                    &numbers,
                    display,
                    kind,
                    &fade,
                );
                if blocks.is_empty() {
                    return 0;
                }
                let edge = caption_edge(style.font_size);
                dialogue_stack_height(&blocks, edge)
                    + edge
                    + style.top_inset.unwrap_or(edge).max(3)
            },
            |surface, style| {
                let style = draw_panel.unwrap_or(style);
                if kind == Module::PoliceRadio {
                    if let Some(caption) = caption.as_ref() {
                        draw_caption(surface, style, caption, display, kind);
                    }
                    return;
                }
                let blocks = dialogue_blocks(
                    surface,
                    style,
                    caption.as_ref(),
                    &secondary,
                    &companions,
                    &numbers,
                    display,
                    kind,
                    &fade,
                );
                pose_drawn.set(true);
                let mut slides = pose_slides.borrow_mut();
                let mut new_top = pose_new.borrow_mut();
                let mut ghosts = pose_ghosts.borrow_mut();
                let mut new_blocks = pose_blocks_new.borrow_mut();
                draw_dialogue_stack(
                    surface,
                    style,
                    &blocks,
                    255,
                    Some(&mut DialoguePose {
                        now: pose_now,
                        animate: pose_animate,
                        prev_top: &pose_prev,
                        slides: &mut slides,
                        new_top: &mut new_top,
                        prev_blocks: &pose_prev_blocks,
                        ghosts: &mut ghosts,
                        new_blocks: &mut new_blocks,
                    }),
                );
            },
        );
        if pose_drawn.get() {
            self.dialogue_slide = pose_slides.into_inner();
            self.dialogue_top = pose_new.into_inner();
            self.dialogue_ghosts = pose_ghosts.into_inner();
            self.dialogue_last_blocks = pose_blocks_new.into_inner();
        }
        if changed {
            self.caption = caption;
            self.companions = companions;
            self.secondary = secondary;
            self.numbers = numbers;
        }
        self.dialogue_since = since;
    }

    fn broadcasts(
        &mut self,
        broadcasts: Vec<FeedEntry>,
        panel: Option<HudPanel>,
        font_family: &str,
        display: Display,
        modified: bool,
        animate: bool,
        anchor_right: bool,
        now: Instant,
    ) {
        let was_upstream = self.upstream_caption_mode;
        if was_upstream {
            self.leave_upstream_captions();
        }
        let changed =
            self.caption.take().is_some() || self.police_broadcasts != broadcasts || was_upstream;
        let was_animating = self.broadcast_slide.is_some()
            || self.radio_switch.is_some()
            || self.panel_motion.is_some();
        let newest_arrived = match (broadcasts.first(), self.police_broadcasts.first()) {
            (Some(incoming), Some(old)) => incoming.broadcast.started_at > old.broadcast.started_at,
            (Some(_), None) => true,
            _ => false,
        };
        // `leave` 记的是"上一帧列表里的下标"，只对纯删除（某条过期/被清掉）成立：
        // 新播报插到最前面并挤掉最旧一条时，新旧下标会整体错一位，把最旧可见行
        // 当成被移走的那行去收空隙（顶部那一行会被裁掉一下）。所以只在不是
        // "新播报到达"的情况下才做留空动画。
        let leave = if newest_arrived {
            None
        } else {
            removed_broadcast(&self.police_broadcasts, &broadcasts).and_then(|index| {
                self.broadcast_heights
                    .get(index)
                    .copied()
                    .filter(|height| *height > 0)
                    .map(|height| (index, height))
            })
        };
        if !animate {
            // 关闭动效（reducedMotion）：展开/收起与切句分层都直接到终态。
            self.broadcast_slide = None;
            self.radio_switch = None;
            self.panel_motion = None;
            self.panel_collapse = None;
        }
        // 面板展开/收起：点（50 ms）→ 竖线（80 ms）→ 横向面板（230 ms），
        // 收起反向 300 ms；收起期间保留最后一帧继续画。
        let has_content = !broadcasts.is_empty() && panel.is_some();
        if animate {
            if has_content {
                if self.panel_collapse.take().is_some()
                    || (self.panel_motion.is_none() && !self.visible)
                {
                    self.panel_motion = Some(PanelMotion {
                        started: now,
                        expanding: true,
                        anchor_right,
                    });
                }
            } else if self.panel_motion.is_some() || self.panel_collapse.is_some() || self.visible {
                if self.panel_collapse.is_none() {
                    if let Some(stored) = self.panel {
                        if !self.police_broadcasts.is_empty() {
                            self.panel_collapse = Some(PanelCollapse {
                                rows: self.police_broadcasts.clone(),
                                panel: stored,
                            });
                        }
                    }
                }
                if self.panel_collapse.is_some() {
                    let anchor_right = self
                        .panel_motion
                        .map_or(anchor_right, |motion| motion.anchor_right);
                    if !self.panel_motion.is_some_and(|motion| !motion.expanding) {
                        self.radio_switch = None;
                        self.broadcast_slide = None;
                        self.panel_motion = Some(PanelMotion {
                            started: now,
                            expanding: false,
                            anchor_right,
                        });
                    }
                } else {
                    self.panel_motion = None;
                }
            }
        }
        if animate {
            if let Some(motion) = self.panel_motion.filter(|motion| !motion.expanding) {
                let elapsed = now.saturating_duration_since(motion.started);
                if let Some(reveal) = hud_motion::collapse_reveal(elapsed) {
                    if let Some(collapse) = self.panel_collapse.clone() {
                        // 收起阶段：最后一帧文字原样保留，只裁越来越小的可见区域。
                        let pages = self.broadcast_page_indices(&collapse.rows, now);
                        let rows = &collapse.rows;
                        let mut drawn_heights = Vec::new();
                        let mut drawn_parts = Vec::new();
                        self.reveal = Some((reveal, motion.anchor_right));
                        self.render_content(
                            Some(collapse.panel),
                            font_family,
                            true,
                            |surface, style| broadcast_panel_height(surface, style, rows, display),
                            |surface, style| {
                                let (_, heights, parts, _) = draw_broadcast_rows(
                                    surface,
                                    style,
                                    rows,
                                    &pages,
                                    now,
                                    display,
                                    None,
                                    RadioFrame::full(),
                                    None,
                                    &[],
                                    None,
                                );
                                drawn_heights = heights;
                                drawn_parts = parts;
                            },
                        );
                        if !drawn_heights.is_empty() {
                            self.broadcast_heights = drawn_heights;
                        }
                        if !drawn_parts.is_empty() {
                            self.broadcast_parts = drawn_parts;
                        }
                        self.broadcast_pages = pages;
                        self.broadcast_paginated = false;
                        return;
                    }
                }
                // 收起完成：清掉最后一帧并隐藏窗口。
                self.panel_motion = None;
                self.panel_collapse = None;
                self.radio_switch = None;
                self.broadcast_slide = None;
                self.police_broadcasts.clear();
                self.last_shown.clear();
                self.broadcast_heights.clear();
                self.broadcast_pages.clear();
                self.broadcast_paginated = false;
                self.render_content(None, font_family, true, |_, _| 0, |_, _| {});
                return;
            }
        }
        if !has_content {
            // 没有内容可画也没有开始时，任何未完成的切句过渡都立刻作废。
            self.radio_switch = None;
        }
        if animate && has_content {
            if let Some(motion) = self.panel_motion.filter(|motion| motion.expanding) {
                let elapsed = now.saturating_duration_since(motion.started);
                match hud_motion::expand_reveal(elapsed) {
                    Some(reveal) => self.reveal = Some((reveal, motion.anchor_right)),
                    None => self.panel_motion = None,
                }
            }
        }
        // 切句分层动效：新句到达时先让旧句退场（锁住旧排版），到点原子换新句；
        // 快速连播只把待提交的一句换成最新的，中间句不单独上屏。
        if animate {
            if let Some(newest) = broadcasts.first() {
                if newest_arrived {
                    let exit_done = self.radio_switch.as_ref().is_none_or(|switch| {
                        switch.leaving.is_none()
                            || now.saturating_duration_since(switch.started) >= RADIO_EXIT
                    });
                    match self.radio_switch.take() {
                        Some(switch) if !exit_done => {
                            self.radio_switch = Some(RadioSwitch {
                                incoming: newest.clone(),
                                ..switch
                            });
                        }
                        _ => {
                            // 没有正在退场的旧句，或屏上那句已经在进入阶段：
                            // 把当前这一帧整屏锁成旧内容，重新走退场。
                            let leaving = self.leaving_rows();
                            self.radio_switch = Some(RadioSwitch {
                                started: now,
                                leaving,
                                leaving_heights: self.broadcast_heights.clone(),
                                incoming: newest.clone(),
                            });
                        }
                    }
                } else if let Some(switch) = self.radio_switch.as_mut() {
                    // 同一句文字还在补全时，待提交的新句跟着刷新，不重新计时。
                    switch.incoming = newest.clone();
                }
            }
        }
        if animate && has_content && (newest_arrived || leave.is_some()) {
            self.broadcast_slide = Some(BroadcastSlide {
                started: now,
                leave,
            });
        }
        let mut leave_gap = None;
        if let Some(slide) = self.broadcast_slide {
            let elapsed = now.saturating_duration_since(slide.started);
            if elapsed >= POLICE_SCROLL_DURATION {
                self.broadcast_slide = None;
            } else {
                let time = elapsed.as_secs_f64() / POLICE_SCROLL_DURATION.as_secs_f64();
                let settled = f64::from(ui_motion::ease_in_out_cubic(time as f32));
                let exiting = self.radio_switch.as_ref().is_some_and(|switch| {
                    switch.leaving.is_some()
                        && now.saturating_duration_since(switch.started) < RADIO_EXIT
                });
                leave_gap = if exiting {
                    None
                } else {
                    slide.leave.map(|(index, height)| {
                        (index, (f64::from(height) * (1.0 - settled)).round() as i32)
                    })
                };
            }
        }
        // 这一帧第 0 行画什么、怎么动：退场阶段画锁住的旧句，退场结束后换成新句。
        let mut shown_entries: Vec<FeedEntry> = broadcasts.clone();
        let mut frame = RadioFrame::full();
        let mut demoted_frame: Option<RadioFrame> = None;
        let mut enter_eased: Option<f64> = None;
        // 入场动画要按「切句前各行的高度」算每行原来在哪；这份高度在切换时
        // 记下来，整段动画都用它（用上一帧的高度只会让第一帧有偏移）。
        let mut enter_heights: Vec<i32> = Vec::new();
        if animate {
            if let Some(switch) = self.radio_switch.clone() {
                let elapsed = now.saturating_duration_since(switch.started);
                let same = switch
                    .leaving
                    .as_ref()
                    .and_then(|rows| rows.first())
                    .is_some_and(|leaving| {
                        same_radio_identity(
                            &leaving.broadcast.caption,
                            &switch.incoming.broadcast.caption,
                        )
                    });
                let exit = if switch.leaving.is_some() {
                    RADIO_EXIT
                } else {
                    Duration::ZERO
                };
                let enter = if same {
                    RADIO_ENTER_SAME
                } else {
                    RADIO_ENTER_CROSS
                };
                if elapsed < exit {
                    if let Some(rows) = &switch.leaving {
                        let fraction = elapsed.as_secs_f64() / exit.as_secs_f64();
                        // 旧画面只淡到 RADIO_FADE_FLOOR（不是全黑），新画面再从
                        // 同一个亮度淡入：两段重叠，切换时不会黑一下。
                        let fade = ((255.0 - f64::from(RADIO_FADE_FLOOR) * fraction) as i32)
                            .clamp(0, 255) as u8;
                        frame = RadioFrame {
                            label_opacity: if same { 255 } else { fade },
                            body_opacity: fade,
                            label_dx: 0,
                            label_dy: 0,
                            body_dx: 0,
                            body_dy: 0,
                        };
                        // 退场这一小段整屏仍是旧内容，容器大小不会先跳。
                        shown_entries = rows.clone();
                    }
                } else if elapsed >= exit + enter {
                    self.radio_switch = None;
                } else {
                    let fraction =
                        ((elapsed - exit).as_secs_f64() / enter.as_secs_f64()).clamp(0.0, 1.0);
                    let eased = f64::from(ui_motion::ease_out_quint(fraction as f32));
                    enter_eased = Some(eased);
                    enter_heights = switch.leaving_heights.clone();
                    let from = f64::from(RADIO_FADE_FLOOR);
                    let opacity =
                        (from + (255.0 - from) * eased).round().clamp(0.0, 255.0) as u8;
                    frame = if same {
                        RadioFrame {
                            label_opacity: 255,
                            body_opacity: opacity,
                            label_dx: 0,
                            label_dy: 0,
                            body_dx: -((1.0 - eased) * f64::from(RADIO_BODY_SLIDE_SAME)).round()
                                as i32,
                            body_dy: 0,
                        }
                    } else {
                        RadioFrame {
                            label_opacity: opacity,
                            body_opacity: opacity,
                            label_dx: 0,
                            label_dy: ((1.0 - eased) * f64::from(RADIO_LABEL_RISE)).round() as i32,
                            body_dx: -((1.0 - eased) * f64::from(RADIO_BODY_SLIDE_CROSS)).round()
                                as i32,
                            body_dy: ((1.0 - eased) * f64::from(RADIO_LABEL_RISE)).round() as i32,
                        }
                    };
                    // 被顶下去的那条：从满亮（或退场时的亮度）淡到旧行的灰度，
                    // 同时从右下方向左上方斜着滑回旧行的位置（块式缩进 → 旧行靠左）。
                    // 起点接住退场结束时的亮度：跨身份时两者都是 35%；同身份时
                    // 标签保持满亮、正文从 35% 接上，不出现亮度回跳。
                    let target = f64::from(OLD_ROW_ALPHA);
                    let label_start = if same { 255.0 } else { from };
                    let body_start = from;
                    let label_dim = (label_start + (target - label_start) * eased)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    let body_dim = (body_start + (target - body_start) * eased)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    demoted_frame = Some(RadioFrame {
                        label_opacity: label_dim,
                        body_opacity: body_dim,
                        label_dx: 0,
                        label_dy: 0,
                        body_dx: 0,
                        body_dy: 0,
                    });
                }
            }
        }
        // A message that had to be split shares its reading time across its
        // pages, so a long line is not rushed by a fixed interval. The split is
        // matched by audio id, so a new line cannot inherit an old line's pages.
        let pages = self.broadcast_page_indices(&shown_entries, now);
        let mut paginated = self.broadcast_paginated;
        let advance = paginated && pages != self.broadcast_pages;
        let mut drawn_heights = Vec::new();
        let mut drawn_parts = Vec::new();
        let rows = &shown_entries;
        // 切句入场时用「切句前各行的高度」算「各行原来在哪」，让旧行从原位
        // 滑到新位置而不是瞬移；没有切换时用上一帧的高度即可。
        let previous_heights = if enter_heights.is_empty() {
            self.broadcast_heights.clone()
        } else {
            enter_heights.clone()
        };
        self.render_content(
            panel.filter(|_| !broadcasts.is_empty()),
            font_family,
            changed
                || modified
                || was_animating
                || self.broadcast_slide.is_some()
                || self.panel_motion.is_some()
                || self.radio_switch.is_some()
                || advance,
            // 面板高度是布局给的定额，能显示几行由它说了算——于是「设置 6 条」
            // 常常只画得出 4 条。这里按内容量体，窗口跟着行数长高（行数调用侧
            // 已按设置截断）。
            |surface, style| broadcast_panel_height(surface, style, rows, display),
            |surface, style| {
                let (paged, heights, parts, _) = draw_broadcast_rows(
                    surface,
                    style,
                    rows,
                    &pages,
                    now,
                    display,
                    leave_gap,
                    frame,
                    demoted_frame,
                    &previous_heights,
                    enter_eased,
                );
                paginated = paged;
                drawn_heights = heights;
                drawn_parts = parts;
            },
        );
        if !drawn_heights.is_empty() {
            self.broadcast_heights = drawn_heights;
        }
        if !drawn_parts.is_empty() {
            self.broadcast_parts = drawn_parts;
        }
        self.broadcast_pages = pages;
        self.broadcast_paginated = paginated && !broadcasts.is_empty() && panel.is_some();
        self.last_shown = shown_entries;
        if changed {
            self.police_broadcasts = broadcasts;
        }
    }

    /// 切句退场时要锁住的上一帧内容；面板上还没有内容时返回 `None`。
    fn leaving_rows(&self) -> Option<Vec<FeedEntry>> {
        (!self.last_shown.is_empty()).then(|| self.last_shown.clone())
    }

    /// 每条警频当前该显示第几页（按自己的阅读时长与音频 id 对应的切页数）。
    fn broadcast_page_indices(&self, rows: &[FeedEntry], now: Instant) -> Vec<usize> {
        rows.iter()
            .enumerate()
            .map(|(index, entry)| {
                let id = &entry.broadcast.caption.audio_id;
                let parts = self
                    .broadcast_parts
                    .get(index)
                    .filter(|(known, _)| known == id)
                    .map_or(1, |(_, parts)| (*parts).max(1));
                let reading = crate::police_feed::reading_seconds(&entry.broadcast.caption);
                let page_ms = crate::police_feed::page_seconds(reading, parts) * 1000.0;
                let elapsed = now.saturating_duration_since(entry.arrived_at).as_millis() as f64;
                (elapsed / page_ms) as usize
            })
            .collect()
    }

    /// 切回 HearClear 原版警频前清掉上游字幕条状态；下一次经典渲染会按需重画。
    fn leave_upstream_captions(&mut self) {
        self.upstream_captions.reset();
        self.upstream_caption_mode = false;
        self.upstream_caption_epoch = None;
        self.upstream_caption_right = false;
        self.upstream_caption_paint = None;
        self.panel = None;
    }

    /// 切到整套上游外观时，把经典警频窗口留下的排版/切句状态一次清干净。
    fn abandon_classic_caption(&mut self) {
        self.caption = None;
        self.companions.clear();
        self.police_broadcasts.clear();
        self.broadcast_slide = None;
        self.radio_switch = None;
        self.panel_motion = None;
        self.panel_collapse = None;
        self.reveal = None;
        self.last_shown.clear();
        self.broadcast_heights.clear();
        self.broadcast_parts.clear();
        self.broadcast_pages.clear();
        self.broadcast_paginated = false;
        self.panel = None;
    }

    /// 上游 Veyra 警频字幕条一帧：更新多行栈状态机并画到独立尺寸的 Surface。
    #[allow(clippy::too_many_arguments)]
    fn upstream_captions(
        &mut self,
        items: &[upstream::CaptionItem],
        panel: Option<HudPanel>,
        viewport: Option<[i32; 4]>,
        font_family: &str,
        look: &upstream::UpstreamLook,
        letter_spacing: i32,
        reduced_motion: bool,
        anchor_right: bool,
        stack: Option<(f32, bool)>,
        now: Instant,
    ) {
        self.heal_gpu();
        if look.hidden() {
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            self.upstream_stack = None;
            self.upstream_caption_paint = None;
            return;
        }
        if !self.upstream_caption_mode {
            self.abandon_classic_caption();
            self.upstream_caption_mode = true;
            self.upstream_caption_epoch = None;
        }
        if let Some(panel) = panel {
            self.panel = Some(panel);
            self.upstream_caption_right = anchor_right;
            self.upstream_caption_below =
                viewport.is_some_and(|v| panel.bounds[1] + panel.bounds[3] / 2 >= v[1] + v[3] / 2);
        }
        let (Some(viewport), Some(placement)) = (viewport, panel.or(self.panel)) else {
            self.upstream_stack = None;
            self.upstream_caption_paint = None;
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        };
        let wall = match self.upstream_caption_epoch {
            Some(epoch) => now.saturating_duration_since(epoch).as_secs_f64(),
            None => {
                self.upstream_caption_epoch = Some(now);
                0.0
            }
        };
        if self.surface.is_none() {
            let Ok(surface) = self.new_surface(512, 512) else {
                return;
            };
            self.surface = Some(surface);
        }
        let scale = (viewport[2] as f32 / 1920.0)
            .min(viewport[3] as f32 / 1080.0)
            .max(0.2);
        let design_width = viewport[2] as f32 / scale;
        let Some(surface) = &mut self.surface else {
            return;
        };
        surface.set_font_family(font_family);
        // 上游警频按 captionFont 规则：中文用正文字体，纯西文换 Roboto Condensed。
        surface.set_latin_split(true);
        let physical_spacing = (letter_spacing as f32 * scale).round() as i32;
        // 推进/测量期间用设计像素字间距；绘制前再切回物理像素。
        surface.set_letter_spacing(letter_spacing);
        let layout_started = Instant::now();
        let mut frame = {
            let metrics = SurfaceMetrics {
                surface: std::cell::RefCell::new(surface),
                caption_fonts: true,
                look: look.clone(),
                letter_spacing,
            };
            self.upstream_captions.update(
                wall,
                items,
                reduced_motion,
                design_width,
                self.upstream_caption_right,
                &metrics,
            )
        };
        super::frame_timing::record_since(super::frame_timing::LAYOUT, layout_started);
        if !frame.visible || frame.bounds.w <= 0.0 || frame.bounds.h <= 0.0 {
            self.upstream_caption_paint = None;
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        }
        let width = (frame.bounds.w * scale).ceil() as i32;
        // 字幕栈高度按全部行的满高预留，进场逐行展开时只裁切画面，
        // 窗口尺寸保持稳定，避免每一帧都改分层窗口大小。
        let full_height = self.upstream_captions.capacity_height().max(frame.bounds.h);
        let height = (full_height * scale).ceil() as i32;
        // 下半区放置：窗口底边贴着面板底边，但行是从窗口顶边往下排的；只有 1~2 行时
        // 内容会悬在底边上方 80/40 像素。把这一帧的绘制指令整体下移到窗口底边，
        // 才是「贴面板底边向上展开」。
        if self.upstream_caption_below {
            let dy = (full_height - frame.bounds.h).max(0.0);
            if dy > 0.0 {
                upstream::shift_elements_y(&mut frame.elements, dy);
                frame.bounds.y += dy;
            }
        }
        if width <= 0 || height <= 0 {
            return;
        }
        if self.surface.is_none() {
            let Ok(surface) = self.new_surface(width, height) else {
                self.upstream_captions.recycle_elements(frame.elements);
                return;
            };
            self.surface = Some(surface);
        } else if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.size() != [width, height])
            && self
                .surface
                .as_mut()
                .is_none_or(|surface| surface.resize(width, height).is_err())
        {
            self.upstream_captions.recycle_elements(frame.elements);
            return;
        }
        let screen_x = if self.upstream_caption_right {
            placement.bounds[0] + placement.bounds[2] - width
        } else {
            placement.bounds[0]
        };
        // 上游 policeStack：警情卡在上、通报横幅紧随其后，警频字幕条叠在
        // 整叠内容下方；有卡或通报在屏时留 8 设计像素间隔，否则从同一
        // 左上角起（marker 与卡同锚点时）。
        let screen_y = if self.upstream_caption_below {
            // 下半区放置：贴面板底边向上展开（同 radioAnchoredBelow）。
            placement.bounds[1] + placement.bounds[3] - height
        } else {
            placement.bounds[1]
                + stack.map_or(0, |(height, shown)| {
                    ((height + if shown { 8.0 } else { 0.0 }) * scale).round() as i32
                })
        };
        let size = [width, height];
        let origin = [screen_x, screen_y];
        if self.visible
            && self
                .surface
                .as_ref()
                .is_some_and(|surface| surface.size() == size)
            && self.upstream_caption_paint.as_ref().is_some_and(|cache| {
                cache.matches(
                    &frame.elements,
                    frame.bounds,
                    origin,
                    size,
                    scale,
                    font_family,
                    true,
                    physical_spacing,
                )
            })
        {
            // 画面没变：把本帧的绘制指令缓冲还给引擎，下一帧直接复用容量。
            self.upstream_captions.recycle_elements(frame.elements);
            return;
        }
        let Some(surface) = &mut self.surface else {
            self.upstream_captions.recycle_elements(frame.elements);
            return;
        };
        surface.set_font_family(font_family);
        surface.set_latin_split(true);
        surface.set_letter_spacing(physical_spacing);
        let paint_started = Instant::now();
        surface.clear();
        if surface.is_gpu() {
            gpu::paint_elements(surface, &frame.elements, scale, [width, height], true);
        } else {
            let mut painter = SurfacePainter {
                surface,
                scale,
                clip_stack: vec![[0, 0, width, height]],
                caption_fonts: true,
            };
            painter.draw(&frame.elements);
        }
        super::frame_timing::record_since(super::frame_timing::PAINT, paint_started);
        let present_started = Instant::now();
        let status = surface.present(self.hwnd, screen_x, screen_y);
        super::frame_timing::record_since(super::frame_timing::PRESENT, present_started);
        match status {
            PresentStatus::Presented => {
                self.present_retry = false;
                self.frame_presented = true;
                if !self.visible {
                    unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                    self.visible = true;
                }
                // 上一帧的指令缓冲先还回引擎，本帧的缓冲移交给画面缓存。
                if let Some(old) = self.upstream_caption_paint.take() {
                    self.upstream_captions.recycle_elements(old.elements);
                }
                self.upstream_caption_paint = Some(UpstreamPaintCache::new(
                    frame.elements,
                    frame.bounds,
                    origin,
                    size,
                    scale,
                    font_family,
                    true,
                    physical_spacing,
                ));
            }
            PresentStatus::Deferred => {
                self.frame_deferred = true;
                self.present_retry = true;
                self.upstream_captions.recycle_elements(frame.elements);
            }
            PresentStatus::Failed => {
                self.present_retry = true;
                self.upstream_captions.recycle_elements(frame.elements);
            }
        }
    }

    /// 切换到上游外观前清掉常驻卡的显示状态（不播放退出动画）。
    fn abandon_card(&mut self) {
        self.card = None;
        self.card_since = None;
        self.card_first_shown = None;
        self.card_exit_started = None;
        self.card_arrived = None;
        self.card_temporal_fired = None;
        self.card_height = None;
        self.card_target = None;
        self.card_size_from = None;
        self.card_pages = 1;
        self.card_page = 0;
        self.card_rotate_since = None;
        self.card_pages_pending = false;
        self.card_ticker_active = false;
        self.card_footer_key = (None, None);
        self.last_rows.clear();
        self.ghost_rows.clear();
        self.line_since.clear();
        self.animation_settlement = render_policy::AnimationSettlement::default();
        self.panel = None;
        if self.visible {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.visible = false;
        }
    }

    /// 切回常驻卡前清掉上游状态机与窗口状态。
    fn abandon_upstream(&mut self) {
        self.upstream.reset();
        self.upstream_mode = false;
        self.upstream_epoch = None;
        self.upstream_stack = None;
        self.upstream_caption_hint = false;
        self.upstream_paint = None;
        if self.visible {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.visible = false;
        }
        self.panel = None;
    }

    /// 上游状态卡先推进状态机（字幕条需要本帧的 `boardAssetIds`），再按布局面板绘制。
    #[allow(clippy::too_many_arguments)]
    fn upstream_update(
        &mut self,
        snapshot: Option<&upstream::UpstreamStatus>,
        font_family: &str,
        look: &upstream::UpstreamLook,
        letter_spacing: i32,
        audio_now: f64,
        reduced_motion: bool,
        caption_visible: bool,
        status_enabled: bool,
        audio_ids: &[String],
        now: Instant,
    ) -> Option<Frame> {
        self.heal_gpu();
        self.upstream_mode = true;
        if look.hidden() {
            return None;
        }
        let wall = match self.upstream_epoch {
            Some(epoch) => now.saturating_duration_since(epoch).as_secs_f64(),
            None => {
                self.upstream_epoch = Some(now);
                0.0
            }
        };
        if self.surface.is_none() {
            let Ok(surface) = self.new_surface(512, 512) else {
                return None;
            };
            self.surface = Some(surface);
        }
        let surface = self.surface.as_mut()?;
        surface.set_font_family(font_family);
        // 上游状态卡整张卡统一用思源黑体（uiFont），拉丁字符也不换 Roboto Condensed。
        surface.set_latin_split(false);
        surface.set_letter_spacing(letter_spacing);
        let input = Input {
            wall,
            audio_now,
            reduced_motion,
            caption_visible,
            // 上游 inputStatusVisible：showStatus（警情卡显示开关）与频道可见性任一关闭都不显示。
            has_video_area: status_enabled,
            // 真实 HUD 固定沿用上游 300 设计像素上限。
            width_limit: 0.0,
        };
        // 帧耗时分段统计：这一段是排版（文字度量/断行/状态机推进）。
        let layout_started = Instant::now();
        let frame = {
            let metrics = SurfaceMetrics {
                surface: std::cell::RefCell::new(surface),
                caption_fonts: false,
                look: look.clone(),
                letter_spacing,
            };
            self.upstream
                .set_placement(self.upstream_status_right, self.upstream_status_mirrored);
            self.upstream.update(input, snapshot, audio_ids, &metrics)
        };
        super::frame_timing::record_since(super::frame_timing::LAYOUT, layout_started);
        (frame.visible && frame.bounds.w > 0.0 && frame.bounds.h > 0.0).then_some(frame)
    }

    /// 上游 `boardAssetIds`：目前确切显示在状态卡/通报上的确认音频 id。
    fn upstream_board_asset_ids(&self) -> Vec<String> {
        self.upstream.board_asset_ids()
    }

    /// 把已推进的状态卡帧放到布局面板位置并提交 Surface。
    fn upstream_present(
        &mut self,
        frame: Option<Frame>,
        panel: Option<HudPanel>,
        viewport: Option<[i32; 4]>,
        font_family: &str,
        letter_spacing: i32,
    ) {
        self.heal_gpu();
        self.upstream_mode = true;
        if let Some(panel) = panel {
            self.panel = Some(panel);
        }
        let Some(frame) = frame else {
            self.upstream_stack = None;
            self.upstream_paint = None;
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        };
        // 位置与常驻卡共用布局面板（位置预览拖出来的 blocks.police_status.position
        // 或 HUD 布局文件）；卡内容消失后仍沿用上一帧位置播完退场。
        let (Some(viewport), Some(placement)) = (viewport, panel.or(self.panel)) else {
            self.upstream_stack = None;
            self.upstream_paint = None;
            if self.visible {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.visible = false;
            }
            return;
        };
        // 同上游 placement：右半边靠右展开，右下/下半区整卡镜像并从底边向上展开。
        let panel_center_x = placement.bounds[0] + placement.bounds[2] / 2;
        let panel_center_y = placement.bounds[1] + placement.bounds[3] / 2;
        let align_right = panel_center_x >= viewport[0] + viewport[2] / 2;
        let mirrored = align_right && panel_center_y >= viewport[1] + viewport[3] / 2;
        self.upstream_status_right = align_right;
        self.upstream_status_mirrored = mirrored;
        self.upstream_stack = Some((
            frame.bounds.h,
            frame.card.is_some() || frame.banner.is_some(),
            [placement.bounds[0], placement.bounds[1]],
        ));
        let scale = (viewport[2] as f32 / 1920.0)
            .min(viewport[3] as f32 / 1080.0)
            .max(0.2);
        let width = (frame.bounds.w * scale).ceil() as i32;
        let height = (frame.bounds.h * scale).ceil() as i32;
        if width <= 0 || height <= 0 {
            self.upstream_paint = None;
            return;
        }
        let screen_x = if align_right {
            placement.bounds[0] + placement.bounds[2] - width
        } else {
            placement.bounds[0]
        };
        let screen_y = if mirrored {
            placement.bounds[1] + placement.bounds[3] - height
        } else {
            placement.bounds[1]
        };
        let size = [width, height];
        let origin = [screen_x, screen_y];
        let physical_spacing = (letter_spacing as f32 * scale).round() as i32;
        if self.visible
            && self
                .surface
                .as_ref()
                .is_some_and(|surface| surface.size() == size)
            && self.upstream_paint.as_ref().is_some_and(|cache| {
                cache.matches(
                    &frame.elements,
                    frame.bounds,
                    origin,
                    size,
                    scale,
                    font_family,
                    false,
                    physical_spacing,
                )
            })
        {
            // 画面没变：把本帧的绘制指令缓冲还给引擎，下一帧直接复用容量。
            self.upstream.recycle_elements(frame.elements);
            return;
        }
        if self.surface.is_none() {
            let Ok(surface) = self.new_surface(width, height) else {
                self.upstream.recycle_elements(frame.elements);
                return;
            };
            self.surface = Some(surface);
        } else if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.size() != [width, height])
            && self
                .surface
                .as_mut()
                .is_none_or(|surface| surface.resize(width, height).is_err())
        {
            self.upstream.recycle_elements(frame.elements);
            return;
        }
        let Some(surface) = &mut self.surface else {
            return;
        };
        surface.set_font_family(font_family);
        surface.set_latin_split(false);
        surface.set_letter_spacing(physical_spacing);
        let paint_started = Instant::now();
        surface.clear();
        if surface.is_gpu() {
            gpu::paint_elements(surface, &frame.elements, scale, [width, height], false);
        } else {
            let mut painter = SurfacePainter {
                surface,
                scale,
                clip_stack: vec![[0, 0, width, height]],
                caption_fonts: false,
            };
            painter.draw(&frame.elements);
        }
        super::frame_timing::record_since(super::frame_timing::PAINT, paint_started);
        let present_started = Instant::now();
        let status = surface.present(self.hwnd, screen_x, screen_y);
        super::frame_timing::record_since(super::frame_timing::PRESENT, present_started);
        match status {
            PresentStatus::Presented => {
                self.present_retry = false;
                self.frame_presented = true;
                if !self.visible {
                    unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                    self.visible = true;
                }
                // 上一帧的指令缓冲先还回引擎，本帧的缓冲移交给画面缓存。
                if let Some(old) = self.upstream_paint.take() {
                    self.upstream.recycle_elements(old.elements);
                }
                self.upstream_paint = Some(UpstreamPaintCache::new(
                    frame.elements,
                    frame.bounds,
                    origin,
                    size,
                    scale,
                    font_family,
                    false,
                    physical_spacing,
                ));
            }
            PresentStatus::Deferred => {
                self.frame_deferred = true;
                self.present_retry = true;
                self.upstream.recycle_elements(frame.elements);
            }
            PresentStatus::Failed => {
                self.present_retry = true;
                self.upstream.recycle_elements(frame.elements);
            }
        }
    }

    fn card(
        &mut self,
        card: Option<Arc<DisplayCard>>,
        panel: Option<HudPanel>,
        font_family: &str,
        now: Instant,
        review_window: Duration,
    ) {
        // 退出动画：卡片输入消失后不立刻藏窗口，先用上一帧快照继续显示，
        // 整体透明度平滑降到 0，再隐藏。上游 PoliceChannelOverlay 的退出也是
        // 这么走的（保留最后一帧 + 渐隐），这里用缓动让退出更柔和。
        // 此时调用方已经把 card_panel 置空，所以面板取上一帧记住的 self.panel。
        if card.is_none() {
            if let Some(previous) = self.card.clone() {
                let started = *self.card_exit_started.get_or_insert(now);
                let elapsed = now.saturating_duration_since(started);
                if elapsed < CARD_EXIT {
                    let dim = exit_dim(elapsed);
                    let last_panel = self.panel;
                    self.render_content(
                        last_panel,
                        font_family,
                        true,
                        |surface, style| card_height(surface, style, &previous),
                        |surface, style| {
                            let mut discarded = Vec::new();
                            let mut discarded_folded = Vec::new();
                            draw_card_dim(
                                surface,
                                style,
                                &previous,
                                Duration::ZERO,
                                review_window,
                                dim,
                                0,
                                CardFooter::default(),
                                &std::collections::HashMap::new(),
                                now,
                                255,
                                &[],
                                &mut discarded_folded,
                                &mut discarded,
                            );
                        },
                    );
                    return;
                }
                self.card_exit_started = None;
                self.card = None;
                self.card_pages = 1;
                self.card_page = 0;
                self.card_rotate_since = None;
                self.card_pages_pending = false;
                self.card_ticker_active = false;
                self.card_footer_key = (None, None);
                self.card_height = None;
                self.card_target = None;
                self.card_size_from = None;
                self.card_arrived = None;
                self.line_since.clear();
                // 卡片彻底退场：绘制快照和幽灵行一起清掉，
                // 下一张卡重新出现时不会复用上一张的残影（方案 V4 §04.3）。
                self.last_rows.clear();
                self.ghost_rows.clear();
                self.animation_settlement = render_policy::AnimationSettlement::default();
                self.render_content(None, font_family, true, |_, _| 0, |_, _| {});
                return;
            }
            self.card_exit_started = None;
            self.card_ticker_active = false;
            self.animation_settlement = render_policy::AnimationSettlement::default();
            self.render_content(None, font_family, false, |_, _| 0, |_, _| {});
            return;
        }
        // 又有卡片了：取消退出计时，按正常路径绘制。
        self.card_exit_started = None;
        // 事实内容 / 可见输出 / 时间显示 / 布局，四类变化分开判定
        // （方案 V4 §04.2 / E01 / E17）。自然老化、重新确认、时间桶变化都不算
        // 事实内容变化，所以不会重放"新情报"高亮。
        let mut reasons = match (&self.card, &card) {
            (Some(previous), Some(next)) => next.diff(previous),
            (Some(_), None) => RedrawReasons::default(),
            (None, Some(_)) => RedrawReasons {
                content_changed: true,
                visible_changed: true,
                ..RedrawReasons::default()
            },
            (None, None) => RedrawReasons::default(),
        };
        if reasons.content_changed {
            self.card_since = None;
        }
        // 换了一轮警情：旧卡的绘制快照、幽灵行和动画时刻全部清掉，
        // 不让上一轮的行淡出到这一轮来（方案 V4 §04.3：跨轮不留残影）。
        if let (Some(previous), Some(next)) = (&self.card, &card) {
            if previous.incident_epoch != next.incident_epoch {
                self.last_rows.clear();
                self.ghost_rows.clear();
                self.line_since.clear();
                self.card_since = None;
                self.card_first_shown = None;
                self.card_arrived = None;
                self.card_temporal_fired = None;
            }
        }
        // 折叠页轮换：放不下的情报每 6 秒翻一页，不再永远看不到。
        if std::mem::take(&mut self.card_pages_pending) {
            reasons.visible_changed = true;
        }
        // 轮换计时不因内容更新重置：追捕中事实 / 时间桶几秒一变，以前每次
        // `content_changed` 都把页码拨回第 1 页并重计 6 秒，后面的页永远轮不到
        // （「还有 N 条情报」一直停在第 1 页）。只有回到单页才复位页码。
        if self.card_pages <= 1 {
            if self.card_page != 0 {
                self.card_page = 0;
                reasons.visible_changed = true;
            }
            self.card_rotate_since = Some(now);
        } else {
            let since = *self.card_rotate_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= CARD_ROTATE {
                self.card_page = (self.card_page + 1) % self.card_pages.max(1);
                self.card_rotate_since = Some(now);
                reasons.visible_changed = true;
            }
        }
        // 卡片自己说的"下一次时间变化"到了没有。
        //
        // 模型每 100ms 重建一次卡，正常情况下时间桶一变签名就跟着变；如果
        // 这一轮模型没赶上（旧桶文字还挂在屏幕上），这里按"到货之后过了多久"
        // 兜底强制重画。只比两个时长：卡片里剩下的音频秒、到货后过去的墙钟秒
        // ——两种时钟不直接相减（方案 V4 §04.4）。
        if let Some(next) = &card {
            // 新模型真正到达（built_at/轮次变化）才重置到货基准；同一旧模型
            // 重复对比不能把经过的时间清零，否则会一直提前或重复重绘。
            let new_model = self.card.as_ref().is_none_or(|previous| {
                previous.built_at != next.built_at || previous.incident_epoch != next.incident_epoch
            });
            if new_model {
                self.card_arrived = Some(now);
                self.card_temporal_fired = None;
            }
            if let Some(remaining) = next.seconds_until_temporal_change() {
                let arrived = *self.card_arrived.get_or_insert(now);
                let elapsed = now.saturating_duration_since(arrived).as_secs_f64();
                if elapsed >= remaining && self.card_temporal_fired != Some(next.built_at) {
                    self.card_temporal_fired = Some(next.built_at);
                    reasons.temporal_changed = true;
                }
            }
        } else {
            self.card_temporal_fired = None;
        }
        // 底部右侧的动态提示：折叠页轮换倒计时 / 自动收起卡（已归档、结束摘要）的收起倒计时。
        let collapse_in = card.as_ref().and_then(|card| {
            let at = card.collapse_at?;
            let total = (at - card.built_at).max(0.0);
            let arrived = *self.card_arrived.get_or_insert(now);
            let spent = now.saturating_duration_since(arrived).as_secs_f64();
            Some((total - spent).max(0.0).ceil() as u32)
        });
        let rotate_in = if self.card_pages > 1 {
            let since = *self.card_rotate_since.get_or_insert(now);
            let spent = now.saturating_duration_since(since).as_secs_f64();
            Some((CARD_ROTATE.as_secs_f64() - spent).max(0.0).ceil() as u32)
        } else {
            None
        };
        let footer_info = CardFooter {
            rotate_in,
            collapse_in,
        };
        // 倒计时一秒一跳：模型没变，但底部数字变了，也要强制画一次。
        let footer_key = (footer_info.rotate_in, footer_info.collapse_in);
        if self.card_footer_key != footer_key {
            self.card_footer_key = footer_key;
            reasons.visible_changed = true;
        }
        let elapsed = if card.is_some() && panel.is_some() {
            let since = *self.card_since.get_or_insert(now);
            now.saturating_duration_since(since)
        } else {
            self.card_since = None;
            Duration::ZERO
        };
        // 整卡淡入（需求 §8）：只在卡第一次出现时做，内容变化不重放。
        match (&self.card, &card) {
            (None, Some(_)) => {
                self.card_first_shown = Some(now);
            }
            (Some(_), None) => {
                self.card_first_shown = None;
            }
            _ => {}
        }
        let fade_in = match self.card_first_shown {
            Some(since) => {
                let elapsed = now.saturating_duration_since(since).as_secs_f32();
                ui_motion::alpha(ui_motion::fade_in(elapsed / CARD_FADE_IN.as_secs_f32()))
            }
            None => 255,
        };
        // 删除的事实先记成「幽灵行」，下一帧起在原位淡出 220ms。
        // 这里只读上一帧提交过的幽灵行，不提前取走：没画成功就不能改快照。
        let ghosts: Vec<(String, i32, Instant)> =
            render_policy::active_ghosts(&self.ghost_rows, now, CARD_EXIT_FADE);
        // 高度过渡（内容变多/变少时在 190ms 内平滑长/缩，行不会被硬切）。
        // 起点是"上一次真正画出来的高度"，不是上一次的目标高度（方案 V4 §04.3）。
        let transition = self
            .card_size_from
            .filter(|(_, start)| now.saturating_duration_since(*start) < CARD_GROW);
        // 动画还在跑吗：行高亮、幽灵淡出、整卡淡入、高度过渡。
        let line_animating = self
            .line_since
            .values()
            .any(|since| now.saturating_duration_since(*since) < CARD_HIGHLIGHT);
        // 动画还在跑吗：行高亮、幽灵淡出、整卡淡入、高度过渡，以及超宽单行的
        // 走马灯（滚动一天没完就一天要继续重画）。
        reasons.animation_active = line_animating
            || !ghosts.is_empty()
            || transition.is_some()
            || fade_in < 255
            || self.card_ticker_active;
        // 上一帧仍在动画、这一帧已到终点时，强制画一次终态帧；提交成功后恢复按需重绘。
        let animation_active = reasons.animation_active;
        let dirty = self.animation_settlement.redraw(reasons);
        // 片段级变化检测：先按指纹登记首次出现时刻，再算每个片段的年龄。
        // 只保留当前卡面还存在的指纹，避免长期运行时表无限增长。
        // 没打算重画的时候别登记：登记了就等于"这一行刚出现"，
        // 下次真画出来时淡入会从半途开始（方案 V4 §04.3）。
        let mut motion = std::collections::HashMap::new();
        if dirty {
            if let Some(next) = &card {
                // §04.2 / E13：动画表按片段登记，一段变了只重播它自己。
                let live: Vec<u64> = next
                    .heading
                    .spans
                    .iter()
                    .map(fragment_key)
                    .chain(next.blocks.iter().flat_map(|block| {
                        block
                            .lines
                            .iter()
                            .flat_map(|line| line.spans.iter().map(fragment_key))
                            .chain(block.people.iter().flat_map(|person| {
                                person
                                    .lines
                                    .iter()
                                    .flat_map(|line| line.spans.iter().map(fragment_key))
                            }))
                    }))
                    .collect();
                self.line_since.retain(|key, _| live.contains(key));
                for key in live {
                    let since = *self.line_since.entry(key).or_insert(now);
                    motion.insert(key, now.saturating_duration_since(since));
                }
            } else {
                self.line_since.clear();
            }
        }
        // 高度过渡的起点和终点都用已提交的状态算，避免闭包借用 self。
        let committed_target = self.card_target;
        let committed_height = self.card_height;
        let mut pending_transition = transition;
        let mut target_height: Option<i32> = None;
        let mut presented_height: Option<i32> = None;
        let mut drawn_rows: Vec<(u64, String, i32)> = Vec::new();
        // 因为容量/高度被折叠（仍存在于卡面逻辑里）的行身份：它们不是
        // 被删除的事实，不能生成幽灵行（issue 07）。
        let mut folded_rows: Vec<u64> = Vec::new();
        let mut pages = self.card_pages;
        let page = self.card_page;
        let mut ticker_now = self.card_ticker_active;
        let outcome = self.render_content(
            panel.filter(|_| card.is_some()),
            font_family,
            dirty,
            |surface, style| {
                let target = card.as_ref().map_or(0, |card| {
                    let layout = CardLayout::measure(surface, style, card);
                    ticker_now = layout.has_ticker();
                    layout.height()
                });
                target_height = Some(target);
                // 目标高度变了：从上次实际绘制的高度起步，这一帧先停在旧高度，
                // 免得先跳到新高度再反向收缩回来。
                if pending_transition.is_none() && committed_target != Some(target) {
                    if let Some(from) = committed_height {
                        pending_transition = Some((from, now));
                    }
                }
                let height = match pending_transition {
                    Some((from, start)) => {
                        let elapsed = now.saturating_duration_since(start);
                        if elapsed >= CARD_GROW {
                            target
                        } else {
                            let t =
                                (elapsed.as_secs_f32() / CARD_GROW.as_secs_f32()).clamp(0.0, 1.0);
                            let eased = ui_motion::ease_in_out_cubic(t);
                            (from as f32 + (target - from) as f32 * eased).round() as i32
                        }
                    }
                    None => target,
                };
                presented_height = Some(height);
                height
            },
            |surface, style| {
                if let Some(card) = &card {
                    pages = draw_card(
                        surface,
                        style,
                        card,
                        elapsed,
                        review_window,
                        page,
                        footer_info,
                        &motion,
                        now,
                        fade_in,
                        &ghosts,
                        &mut folded_rows,
                        &mut drawn_rows,
                    );
                }
            },
        );
        // 只有真正提交了画面才更新绘制快照（方案 V4 §04.3 / E02）。
        // Skipped 保留上一帧快照（不清空、不产生幽灵行）；Failed 不提交，
        // 下一次重试；Hidden 清掉视觉状态，重新显示时不会复用旧残影。
        match render_policy::snapshot_action(outcome) {
            render_policy::SnapshotAction::Commit => {
                // 被删掉的事实在原位淡出（需求 §7.7）：上一帧有、这一帧没有的行，
                // 保留文字和纵坐标，交给下一帧按 220ms 淡出。
                // 判定用行的"身份"（背后的事实），不用行号：前面插入一行不会
                // 让后面的行被误判成删除（方案 V4 §04.3 / E02）。
                let live_rows: Vec<u64> = drawn_rows
                    .iter()
                    .map(|(identity, _, _)| *identity)
                    .collect();
                self.card_present_seq = self.card_present_seq.wrapping_add(1);
                let built_at = card.as_ref().map(|card| card.built_at);
                // 去重签名忽略 present_seq/built_at：只换文字、行身份与高度都不变的
                // 重绘（例如「通报载具」→「最后已知载具」）必须靠文字/时间/布局
                // 指纹才能记下来，否则真实提交的 Presented 会被 emit_once 吞掉。
                let visible_signature = card
                    .as_ref()
                    .map(|card| card.visible_signature().to_string());
                let temporal_signature = card
                    .as_ref()
                    .map(|card| card.temporal_signature().to_string());
                let layout_signature = card
                    .as_ref()
                    .map(|card| card.layout_signature().to_string());
                crate::trace::emit_once(
                    "card.render",
                    "card.render",
                    serde_json::json!({
                        "channel": "police",
                        "outcome": "Presented",
                        "present_seq": self.card_present_seq,
                        "built_at": built_at,
                        "actual_visible_ids": live_rows,
                        "presented_height": presented_height,
                        "target_height": target_height,
                        "folded_pages": pages,
                        "visible_signature": visible_signature,
                        "temporal_signature": temporal_signature,
                        "layout_signature": layout_signature,
                    }),
                );
                let mut ghosts = ghosts;
                for (_, text, y) in render_policy::removed_rows(&self.last_rows, &live_rows)
                    .into_iter()
                    .filter(|(identity, _, _)| !folded_rows.contains(identity))
                {
                    ghosts.push((text, y, now));
                }
                self.last_rows = drawn_rows;
                self.ghost_rows = ghosts;
                if let Some(presented) = presented_height {
                    self.card_height = Some(presented);
                }
                if let Some(target) = target_height {
                    self.card_target = Some(target);
                }
                self.card_size_from = pending_transition
                    .filter(|(_, start)| now.saturating_duration_since(*start) < CARD_GROW);
                self.card = card;
                self.card_ticker_active = ticker_now;
                let pages = pages.max(1);
                if self.card_pages != pages {
                    self.card_pages_pending = true;
                }
                self.card_pages = pages;
                if self.card_page >= self.card_pages {
                    self.card_page = 0;
                }
            }
            render_policy::SnapshotAction::Reset => {
                // 面板不在前台时每帧都会走到这里；按签名去重，只记一次
                // 「已隐藏」，与 Presented 共用 card.render 键，再次显示时签名变化。
                crate::trace::emit_once(
                    "card.render",
                    "card.render",
                    serde_json::json!({
                        "channel": "police",
                        "outcome": "Hidden",
                        "present_seq": self.card_present_seq,
                        "actual_visible_ids": Vec::<u64>::new(),
                    }),
                );
                self.last_rows.clear();
                self.ghost_rows.clear();
                self.line_since.clear();
                self.card_since = None;
                self.card = None;
                self.card_pages = 1;
                self.card_page = 0;
                self.card_rotate_since = None;
                self.card_pages_pending = false;
                self.card_ticker_active = false;
                self.card_footer_key = (None, None);
                self.card_height = None;
                self.card_target = None;
                self.card_size_from = None;
                self.card_arrived = None;
                self.card_temporal_fired = None;
            }
            // 这一帧没画：上一帧的快照原样留着（行、幽灵、动画时刻都不动）。
            render_policy::SnapshotAction::Keep => {
                crate::trace::debug(
                    "card.render",
                    serde_json::json!({
                        "channel": "police",
                        "outcome": format!("{outcome:?}"),
                        "present_seq": self.card_present_seq,
                        "dirty": dirty,
                    }),
                );
            }
        }
        self.animation_settlement
            .after(outcome, animation_active || self.card_ticker_active);
    }
}

impl Drop for CaptionWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// 约 60fps 的帧间隔（合成器不可用时的定时器兜底节拍）。
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
/// 定时器会提前百微秒级唤醒；最后留一小段自旋把提交时刻对到帧点。
const FRAME_SPIN_MARGIN: Duration = Duration::from_micros(600);
/// 拿不到合成器刷新率时的帧间隔下限（旧行为）：超过约 220Hz 的高刷屏隔一拍
/// 提交，240Hz 显示器约 120fps，避免渲染线程无意义地空转。
const VSYNC_MIN_FRAME_FALLBACK: Duration = Duration::from_micros(4_500);
/// 真实刷新率超过这个值时隔一拍提交（240Hz 档次按 120fps 走）。
const HALVE_REFRESH_ABOVE_HZ: u32 = 200;
/// 每隔多少帧重新探测一次刷新率（切换显示器/改分辨率/换刷新率时跟上）。
const REFRESH_PROBE_FRAMES: u32 = 240;
/// GPU 路径下 Present 被延后时的重试间隔：短等待，尽快把这一帧补上。
const GPU_RETRY_WAIT: Duration = Duration::from_millis(1);

/// 查询合成器的真实刷新率并换算成「两次提交的最小间隔」。
///
/// 上游刷新周期 = 1/refresh；下限取周期的 3/4 再乘隔拍倍数：正常每次
/// `DwmFlush` 正好阻塞一个刷新周期，比下限略长，不会误判；真的比下限还快
/// 时才等下一拍。拿不到合成信息（返回失败、分子分母非法、超出合理范围）
/// 一律返回 `None`，调用方保留上一次成功值或旧常量。
fn probe_min_frame() -> Option<Duration> {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
    let mut info: DWM_TIMING_INFO = unsafe { zeroed() };
    info.cbSize = std::mem::size_of::<DWM_TIMING_INFO>() as u32;
    let result = unsafe { DwmGetCompositionTimingInfo(0, &mut info) };
    if result < 0 {
        return None;
    }
    let denominator = info.rateRefresh.uiDenominator;
    if denominator == 0 {
        return None;
    }
    let hz = (f64::from(info.rateRefresh.uiNumerator) / f64::from(denominator)).round() as i64;
    if !(20..=1000).contains(&hz) {
        return None;
    }
    let period_ns = 1_000_000_000u64 / hz as u64;
    let divisor: u64 = if hz as u32 > HALVE_REFRESH_ABOVE_HZ {
        2
    } else {
        1
    };
    Some(Duration::from_nanos(
        period_ns.saturating_mul(divisor) * 3 / 4,
    ))
}

/// 帧调度器：优先用 `DwmFlush` 对齐桌面合成器的刷新节拍，让每帧都在下一个
/// 刷新周期准时上屏（上游 QML 的 `FrameAnimation` 也是跟随刷新率驱动）。
/// 纯定时器按 60Hz 推进时，与显示器（常见 59.94Hz / 120Hz / 144Hz）存在相位
/// 漂移，会周期性地跳帧或重复帧，看起来就是「偶尔一顿」；跟拍合成器之后，
/// 60Hz 屏稳定 60fps、120/144Hz 屏稳定 120/144fps，且和桌面合成同相。
/// 合成器不可用（远程桌面、关闭 DWM 等）时退回高精度定时器的 60fps 节拍。
struct FramePacer {
    timer: HANDLE,
    next: Instant,
    last: Instant,
    vsync: bool,
    instant_flushes: u8,
    /// 两次提交的最小间隔下限：由真实刷新率自适应得出，探测失败时沿用
    /// 上一次成功值；从未探测成功则保持 [VSYNC_MIN_FRAME_FALLBACK]。
    min_frame: Duration,
    /// 距离下次重新探测刷新率还差多少帧。
    probe_countdown: u32,
    /// 最近一次真正提交上屏的时刻：GPU 路径的相位基准。
    ///
    /// `Present` 不再阻塞后，节拍完全由这里推出来：下一帧最早在
    /// 「上次提交 + 一个刷新周期」提交，既不忙等也不会把刷新率拉爆。
    last_present: Option<Instant>,
}

impl FramePacer {
    fn new() -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        let now = Instant::now();
        Self {
            timer,
            next: now,
            last: now,
            vsync: true,
            instant_flushes: 0,
            min_frame: probe_min_frame().unwrap_or(VSYNC_MIN_FRAME_FALLBACK),
            probe_countdown: REFRESH_PROBE_FRAMES,
            last_present: None,
        }
    }

    /// 周期性重新探测刷新率。探测失败保留上一次成功值，不会在两个值之间抖动。
    fn refresh_rate(&mut self) {
        if self.probe_countdown > 0 {
            self.probe_countdown -= 1;
            return;
        }
        self.probe_countdown = REFRESH_PROBE_FRAMES;
        if let Some(min_frame) = probe_min_frame() {
            self.min_frame = min_frame;
        }
    }

    /// 等到下一帧可以提交（GDI 路径）。
    ///
    /// 优先 `DwmFlush` 对齐桌面合成器的刷新节拍；合成器不可用（远程桌面、关闭 DWM）
    /// 时退回高精度定时器。`QualityGovernor` 的 30fps 降级通过额外调用本函数生效。
    fn wait_cpu(&mut self) {
        if self.vsync {
            self.refresh_rate();
            let before = Instant::now();
            let result = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
            if result >= 0 {
                let took = before.elapsed();
                if took < Duration::from_millis(1) {
                    // 合成器没有按刷新节拍阻塞：可能没有启用 DWM，别空转。
                    self.instant_flushes += 1;
                    if self.instant_flushes >= 3 {
                        self.vsync = false;
                        self.next = Instant::now();
                    }
                } else {
                    self.instant_flushes = 0;
                }
                if self.vsync {
                    let now = Instant::now();
                    if now.saturating_duration_since(self.last) < self.min_frame {
                        // 超过 200Hz 的高刷屏：再等一个合成周期，避免空转。
                        let again = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
                        if again < 0 {
                            self.vsync = false;
                            self.next = Instant::now();
                        } else if Instant::now().saturating_duration_since(self.last)
                            < self.min_frame
                        {
                            let deadline = self.last + self.min_frame;
                            self.wait_until(deadline);
                        }
                    }
                    self.last = Instant::now();
                    if self.vsync {
                        return;
                    }
                }
            } else {
                self.vsync = false;
                self.next = Instant::now();
            }
        }
        let now = Instant::now();
        self.next += FRAME_INTERVAL;
        while self.next <= now {
            self.next += FRAME_INTERVAL;
        }
        let deadline = self.next;
        self.wait_until(deadline);
        self.last = Instant::now();
    }

    /// GPU 路径的等待：Present 不再阻塞，节拍完全由刷新率相位控制。
    ///
    /// - `presented_at`：本帧真正提交成功的时刻（有则说明这一帧已经上屏）。
    ///   下一帧最早在「上次提交 + 一个刷新周期」提交，不会早到撞上还没翻转的帧，
    ///   也不会把刷新率拉爆；`extra_cycles` 是 `QualityGovernor` 的 30fps 降级拍数。
    /// - `deferred`：本帧 Present 返回「上一帧还在绘制」，本帧没有提交。
    ///   这时按上一帧的相位等到那个刷新点就立刻重试，不整周期空等。
    /// - 两者都没有：画面静止，按空闲节拍醒来轮询状态（不忙等）。
    fn wait_gpu(&mut self, presented_at: Option<Instant>, deferred: bool, extra_cycles: u32) {
        self.refresh_rate();
        let period = self.min_frame * 4 / 3;
        let now = Instant::now();
        if let Some(at) = presented_at {
            self.last_present = Some(at);
        }
        if deferred {
            let deadline = match self.last_present {
                Some(last) if last + period > now => last + period,
                _ => now + GPU_RETRY_WAIT,
            };
            self.wait_until(deadline);
            self.last = Instant::now();
            return;
        }
        if let Some(last) = self.last_present {
            let deadline = last + period * (1 + extra_cycles);
            if deadline > now {
                self.wait_until(deadline);
            } else if extra_cycles > 0 {
                // 降级到约 30fps：再等一个刷新周期。
                self.wait_until(now + period);
            } else {
                // 画面静止（这一帧没有提交）：按空闲节拍醒来轮询状态，不忙等。
                self.wait_until(now + FRAME_INTERVAL);
            }
            self.last = Instant::now();
            return;
        }
        // 还没有提交过（刚启动或一直在跳过）：沿用原来的空闲节拍，不忙等。
        let interval = period * (1 + extra_cycles);
        if now.saturating_duration_since(self.last) < self.min_frame || extra_cycles > 0 {
            self.wait_until(self.last + interval);
        }
        self.last = Instant::now();
    }

    /// 目标提交间隔（纳秒）：跟拍合成器时取实际刷新周期（`min_frame` 是其
    /// 3/4 倍），否则取 60Hz 定时器兜底间隔。用于超预算降级的帧预算换算。
    fn commit_period_ns(&self) -> u64 {
        if self.vsync {
            (self.min_frame.as_nanos() as u64) * 4 / 3
        } else {
            FRAME_INTERVAL.as_nanos() as u64
        }
    }

    /// 高精度定时器等到 `deadline` 前一点，再短暂自旋收尾。
    fn wait_until(&self, deadline: Instant) {
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let remaining = deadline - now;
            if self.timer == 0 {
                thread::sleep(remaining);
                return;
            }
            if remaining <= FRAME_SPIN_MARGIN {
                while Instant::now() < deadline {
                    std::hint::spin_loop();
                }
                return;
            }
            let wait = remaining - FRAME_SPIN_MARGIN;
            let due = -((wait.as_nanos() / 100).max(1) as i64);
            let armed = unsafe { SetWaitableTimer(self.timer, &due, 0, None, null(), 0) };
            if armed == 0 {
                thread::sleep(wait);
                continue;
            }
            unsafe { WaitForSingleObject(self.timer, INFINITE) };
        }
    }
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        if self.timer != 0 {
            unsafe { CloseHandle(self.timer) };
        }
    }
}

/// 超预算降级的梯子：
///   0 = 全质量；
///   1 = 阴影只保留内环 8 层（砍掉外环 0.08 的 8 层，画面对比度不变、光晕略收）；
///   2 = 在 1 的基础上把重绘频率降到约 30fps（多等一个合成周期再提交）。
///
/// 连续 [OVERRUN_FRAMES] 帧的工作耗时（排版+绘制+上屏）超过帧预算的
/// [OVERRUN_BUDGET_PERCENT]% 才降一级；连续 [RECOVER_FRAMES] 帧回落到预算的
/// [RECOVER_BUDGET_PERCENT]% 以下才升回一级——两边都带迟滞，单帧卡顿不会误触发。
/// 只降低「画得多精细/多频繁」，绝不让 layered window 掉帧（每次提交都是完整画面，
/// 跳过的是重复绘制而不是提交）。`HEARCLEAR_QUALITY_ADAPT=off` 可整体关闭。
struct QualityGovernor {
    enabled: bool,
    level: u8,
    overrun: u32,
    recovered: u32,
    budget_ns: u64,
}

const OVERRUN_FRAMES: u32 = 8;
const RECOVER_FRAMES: u32 = 180;
const OVERRUN_BUDGET_PERCENT: u64 = 85;
const RECOVER_BUDGET_PERCENT: u64 = 60;
/// 降级第 2 级的提交间隔目标（约 30fps）。
const LOW_RATE_INTERVAL_NS: u64 = 33_333_333;

impl QualityGovernor {
    fn new() -> Self {
        let enabled = !std::env::var("HEARCLEAR_QUALITY_ADAPT").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        });
        Self {
            enabled,
            level: 0,
            overrun: 0,
            recovered: 0,
            budget_ns: 0,
        }
    }

    /// 单帧观察：`work_ns` 是排版+绘制+上屏的合计耗时，`commit_ns` 是目标提交间隔。
    fn observe(&mut self, work_ns: u64, commit_ns: u64) {
        if !self.enabled || work_ns == 0 || commit_ns == 0 {
            return;
        }
        self.budget_ns = commit_ns;
        let over_budget = work_ns * 100 > commit_ns * OVERRUN_BUDGET_PERCENT;
        let easy = work_ns * 100 < commit_ns * RECOVER_BUDGET_PERCENT;
        if over_budget {
            self.recovered = 0;
            self.overrun = self.overrun.saturating_add(1);
            if self.overrun >= OVERRUN_FRAMES && self.level < 2 {
                self.overrun = 0;
                self.set_level(self.level + 1);
            }
        } else if easy {
            self.overrun = 0;
            self.recovered = self.recovered.saturating_add(1);
            if self.recovered >= RECOVER_FRAMES && self.level > 0 {
                self.recovered = 0;
                self.set_level(self.level - 1);
            }
        } else {
            // 预算区间内：两边的计数都清掉，避免半好半坏时累积误触发。
            self.overrun = 0;
            self.recovered = 0;
        }
    }

    fn set_level(&mut self, level: u8) {
        if self.level == level {
            return;
        }
        self.level = level;
        SHADOW_LEVEL.store(
            if level >= 1 { 1 } else { 0 },
            std::sync::atomic::Ordering::Relaxed,
        );
        crate::trace::emit(
            "hud.quality",
            serde_json::json!({
                "level": level,
                "budget_us": self.budget_ns / 1000,
                "shadow_taps": if level >= 1 { 8 } else { 16 },
                "low_rate": level >= 2,
            }),
        );
    }

    /// 降级到约 30fps 时每帧额外多等的合成周期数。
    fn extra_waits(&self, commit_ns: u64) -> u32 {
        if self.level < 2 || commit_ns == 0 {
            return 0;
        }
        let cycles = LOW_RATE_INTERVAL_NS.div_ceil(commit_ns).max(1) as u32;
        cycles.saturating_sub(1)
    }
}

/// 当前阴影层数档位（0 = 全部 16 层，1 = 只保留内环 8 层）。绘制线程读。
static SHADOW_LEVEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub(super) fn shadow_level() -> u8 {
    SHADOW_LEVEL.load(std::sync::atomic::Ordering::Relaxed)
}

pub struct Window {
    windows: Vec<CaptionWindow>,
    police_card: CaptionWindow,
    lyrics_window: CaptionWindow,
    /// 快捷键切换频道时左上角的短暂提示。
    toast: CaptionWindow,
    lyrics: lyrics_view::View,
    /// 启动时的渲染后端说明，在 `run()` 开头写入日志。
    render_note: Option<String>,
}

impl Window {
    pub fn create(module: HMODULE) -> Result<Self> {
        // 渲染后端由 HEARCLEAR_RENDER=auto|gpu|gdi 控制；auto/gpu 都优先尝试 GPU，
        // 设备/D2D/DirectComposition 任一初始化失败就整体退回 GDI。
        let preference = gpu::render_preference();
        let mut render_note;
        let gpu_device = match preference {
            gpu::RenderMode::Gdi => {
                render_note = Some("HearClear renderer: gdi (HEARCLEAR_RENDER=gdi)".to_owned());
                None
            }
            gpu::RenderMode::Auto | gpu::RenderMode::Gpu => match gpu::GpuDevice::new() {
                Ok(device) => {
                    render_note = Some(format!(
                        "HearClear renderer: gpu ({})",
                        device.description()
                    ));
                    Some(device)
                }
                Err(error) => {
                    render_note = Some(format!(
                        "HearClear renderer: gdi (GPU unavailable: {error})"
                    ));
                    None
                }
            },
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: CLASS,
            ..unsafe { zeroed() }
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let windows = (0..3)
            .map(|_| CaptionWindow::create(module, gpu_device.clone()))
            .collect::<Result<_>>()?;
        let police_card = CaptionWindow::create(module, gpu_device.clone())?;
        let mut lyrics_window = CaptionWindow::create(module, gpu_device.clone())?;
        // 歌词窗口启用 GPU 持久后台位图：逐字进度变化时只重画变化的行带，
        // 静态行（上一句、下一句、曲名歌手）零成本。
        lyrics_window.retained_gpu = true;
        let toast = CaptionWindow::create(module, gpu_device.clone())?;
        Ok(Self {
            windows,
            police_card,
            lyrics_window,
            toast,
            lyrics: lyrics_view::View::default(),
            render_note: render_note.take(),
        })
    }

    /// 是否仍有窗口配置为 GPU 路径（全部回退 GDI 后恢复 `DwmFlush` 节拍）。
    fn gpu_presenting(&self) -> bool {
        self.windows.iter().any(|window| window.gpu.is_some())
            || self.police_card.gpu.is_some()
            || self.lyrics_window.gpu.is_some()
            || self.toast.gpu.is_some()
    }

    /// 是否有时间驱动的动画在跑（歌词滑入、警频切句、面板展开收起、卡片退场）。
    fn time_animation_active(&self) -> bool {
        self.lyrics.animating()
            || self
                .windows
                .iter()
                .any(CaptionWindow::window_animation_active)
            || self.police_card.window_animation_active()
            || self.lyrics_window.window_animation_active()
    }

    /// 是否还欠一帧动画终态（卡片淡入/高亮/高度过渡结束后要补的那一帧）。
    fn animation_settlement_pending(&self) -> bool {
        self.windows
            .iter()
            .any(|window| window.animation_settlement.pending())
            || self.police_card.animation_settlement.pending()
            || self.lyrics_window.animation_settlement.pending()
    }

    /// 处理 GPU 故障：致命错误退 GDI；设备丢失按退避与次数上限重建共享设备。
    ///
    /// 重建流程：先查旧设备的 `IDXGIFactory::IsCurrent()` 与
    /// `IDCompositionDevice::CheckDeviceState()`（写进日志便于事后定位），再丢掉
    /// 各窗口的旧交换链与视觉树，最后重建共享设备并挂回各窗口；重建失败按
    /// `RebuildLimiter` 的退避重试，超过上限才退 GDI。
    fn handle_gpu_faults(
        &mut self,
        now: Instant,
        log: &Path,
        limiter: &mut RebuildLimiter,
        clock: Instant,
    ) {
        let mut recoverable = false;
        let mut fatal = false;
        for window in self.windows.iter_mut().chain([
            &mut self.police_card,
            &mut self.lyrics_window,
            &mut self.toast,
        ]) {
            match window.surface.as_ref().and_then(Surface::gpu_fault) {
                Some(DeviceFault::Fatal) => fatal = true,
                Some(DeviceFault::Recoverable) => recoverable = true,
                None => {}
            }
            if window.gpu_rebuild_requested {
                recoverable = true;
            }
        }
        if fatal {
            for window in self.windows.iter_mut().chain([
                &mut self.police_card,
                &mut self.lyrics_window,
                &mut self.toast,
            ]) {
                window.fallback_to_gdi("device or present error");
            }
            return;
        }
        if !recoverable {
            return;
        }
        let now_ns = now
            .saturating_duration_since(clock)
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        match limiter.decide(now_ns) {
            RebuildDecision::Backoff => {}
            RebuildDecision::Exhausted => {
                for window in self.windows.iter_mut().chain([
                    &mut self.police_card,
                    &mut self.lyrics_window,
                    &mut self.toast,
                ]) {
                    window.fallback_to_gdi("GPU device lost; rebuild budget exhausted");
                }
            }
            RebuildDecision::Attempt => {
                limiter.begin_attempt(now_ns);
                let healthy = self
                    .windows
                    .iter()
                    .chain([&self.police_card, &self.lyrics_window])
                    .find_map(|window| window.gpu.as_ref())
                    .is_some_and(|device| device.healthy());
                match gpu::GpuDevice::new() {
                    Ok(device) => {
                        limiter.record_success();
                        for window in self.windows.iter_mut().chain([
                            &mut self.police_card,
                            &mut self.lyrics_window,
                            &mut self.toast,
                        ]) {
                            window.reset_gpu_surface();
                            window.gpu = Some(device.clone());
                        }
                        record(
                            log,
                            &format!(
                                "HearClear GPU device rebuilt after device loss (old device healthy={healthy})"
                            ),
                        );
                    }
                    Err(error) => {
                        limiter.record_failure(now_ns);
                        record(
                            log,
                            &format!("HearClear GPU device rebuild failed: {error}"),
                        );
                        if limiter.decide(now_ns) == RebuildDecision::Exhausted {
                            for window in self.windows.iter_mut().chain([
                                &mut self.police_card,
                                &mut self.lyrics_window,
                                &mut self.toast,
                            ]) {
                                window.fallback_to_gdi("GPU device rebuild failed");
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn run(
        &mut self,
        pid: u32,
        shared: &Mutex<Hud>,
        controls: &LiveControls,
        mut report: Option<&mut Report>,
        settings: &Settings,
        directory: &Path,
        log: &Path,
    ) {
        let mut enabled = settings.show_subtitles;
        let mut visible_channels = settings.channels;
        let mut channel_hotkeys = settings.channel_hotkeys();
        let mut settings = settings.clone();
        let settings_file = directory.join("hearclear.json");
        let mut settings_stamp = file_stamp(&settings_file);
        let mut layout = None;
        let mut layout_stamp = None;
        let mut last_layout_error = None;
        let mut last_displays = Channel::ALL.map(|channel| settings.channel_display(channel));
        let mut last_lyrics_mode = None;
        let mut last_lyric_animation = false;
        let mut last_layout: Option<(LayoutInputs, PanelLayout)> = None;
        let mut next_refresh = Instant::now();
        let mut allow_motion = true;
        let mut toggle_key = KeyPress::default();
        let mut setup_key = KeyPress::default();
        let mut channel_keys = Channel::ALL.map(|_| KeyPress::default());
        let mut toast_text = String::new();
        let mut toast_until: Option<Instant> = None;
        let mut toast_dirty = false;
        let mut pacer = FramePacer::new();
        let mut governor = QualityGovernor::new();
        // 设备重建的退避与次数上限（纯逻辑在 `present_policy` 里）。
        let mut rebuild_limiter = RebuildLimiter::new();
        let rebuild_clock = Instant::now();
        // 上一帧看到的游戏前台窗口句柄：游戏窗口被重建时用来发现并整块重画。
        let mut last_game_window: Option<HWND> = None;
        // 上一帧前台区域是否可用（HUD 只在前台可用时绘制）：翻转时记一行日志。
        let mut last_foreground_available: Option<bool> = None;
        // 诊断：电台字幕的上屏状态（哪一句、窗口有没有真的显示）。
        let mut last_radio_caption_key: Option<(String, i64)> = None;
        let mut last_radio_window_visible = false;
        if let Some(note) = self.render_note.take() {
            record(log, &note);
        }
        loop {
            let mut message: MSG = unsafe { zeroed() };
            while unsafe { PeekMessageW(&mut message, 0, 0, 0, PM_REMOVE) } != 0 {
                if message.message == WM_QUIT {
                    return;
                }
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            // 窗口运行时回退到 GDI（设备丢失等）时把说明写进日志。
            for window in self.windows.iter_mut().chain([
                &mut self.police_card,
                &mut self.lyrics_window,
                &mut self.toast,
            ]) {
                if let Some(note) = window.render_note.take() {
                    record(log, &note);
                }
                // 每帧重置提交状态：帧调度要知道这一帧有没有真的上屏。
                window.frame_presented = false;
                window.frame_deferred = false;
            }
            let now = Instant::now();
            let refresh = now >= next_refresh;
            if refresh {
                next_refresh = now + Duration::from_millis(500);
                last_layout = None;
                allow_motion = motion_enabled();
                let stamp = file_stamp(&settings_file);
                if stamp != settings_stamp {
                    match Settings::read(&settings_file) {
                        Ok(next) => {
                            settings_stamp = stamp;
                            if next.show_subtitles != settings.show_subtitles {
                                enabled = next.show_subtitles;
                                record(
                                    log,
                                    &format!(
                                        "HearClear subtitle display {} (settings)",
                                        if enabled { "on" } else { "off" }
                                    ),
                                );
                            }
                            if next.channels != settings.channels {
                                record(
                                    log,
                                    &format!("HearClear channel switches: {:?}", next.channels),
                                );
                            }
                            visible_channels = next.channels;
                            channel_hotkeys = next.channel_hotkeys();
                            controls.apply(&next);
                            settings = next;
                        }
                        Err(error) => {
                            // 读到半截/非法文件时先不记 stamp：下次刷新再试，改好后
                            // 能自动生效，不会因为一次失败以后永不重载。
                            record(log, &format!("HearClear settings update rejected: {error}"))
                        }
                    }
                }

                let target = if settings.use_custom_layout {
                    settings.layout_path(directory)
                } else {
                    Ok(None)
                };
                match target {
                    Ok(path) => {
                        let stamp = path.map(|p| {
                            let stamp = file_stamp(&p);
                            (p, stamp)
                        });
                        if stamp != layout_stamp {
                            layout = reload_layout(stamp.as_ref().map(|(p, _)| p.as_path()), log);
                            layout_stamp = stamp;
                        }
                        last_layout_error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if last_layout_error.as_ref() != Some(&message) {
                            record(log, &format!("HUD layout unavailable: {message}"));
                            last_layout_error = Some(message);
                        }
                        layout_stamp = None;
                        layout = None;
                    }
                }
            }
            let foreground = foreground_bounds(pid);
            // 「所有字幕都不显示」时，日志里要能分清是前台判断失败（游戏在后台/
            // 最小化/前台是辅助窗口）还是总开关被关掉。前台可用状态翻转各记一行。
            if last_foreground_available != Some(foreground.is_some()) {
                last_foreground_available = Some(foreground.is_some());
                record(
                    log,
                    &match foreground {
                        Some(bounds) => format!("HUD foreground available: {bounds:?}"),
                        None => format!("HUD foreground unavailable: {}", foreground_reason(pid)),
                    },
                );
            }
            // 游戏窗口被兼容层/分辨率切换重建后，前台窗口句柄会换新：
            // 覆盖层是独立的顶层窗口，不会跟着游戏窗口一起消失，但要整块重画一次，
            // 按新的位置与尺寸重新提交画面。
            let game_window = foreground_window(pid);
            if game_window != last_game_window {
                if last_game_window.is_some() {
                    record(log, "HearClear game window replaced; overlay repainting");
                }
                last_game_window = game_window;
                for window in self.windows.iter_mut().chain([
                    &mut self.police_card,
                    &mut self.lyrics_window,
                    &mut self.toast,
                ]) {
                    window.invalidate_paint();
                }
            }
            // 覆盖层窗口句柄失效（被外部销毁）：重建窗口与交换链/视觉树，
            // 重建失败按现有逻辑退 GDI。
            for window in self.windows.iter_mut().chain([
                &mut self.police_card,
                &mut self.lyrics_window,
                &mut self.toast,
            ]) {
                if !window.window_valid() && !window.recreate_window() {
                    window.fallback_to_gdi("overlay window handle lost");
                }
            }
            let key = |vk| unsafe { GetAsyncKeyState(i32::from(vk)) < 0 };
            let modifiers = Modifiers {
                ctrl: key(VK_CONTROL),
                shift: key(VK_SHIFT),
                alt: key(VK_MENU),
            };
            let active = foreground.is_some() && !key(VK_LWIN) && !key(VK_RWIN);
            if toggle_key.pressed(settings.toggle_hotkey, key, modifiers, active) {
                enabled = !enabled;
                toast_text = toast_line(
                    &settings,
                    all_subtitles_name(&settings),
                    if enabled { "开" } else { "关" },
                    settings.toggle_hotkey.as_ref().map(ToString::to_string),
                );
                toast_until = Some(now + Duration::from_millis(1200));
                toast_dirty = true;
                record(
                    log,
                    &format!(
                        "HearClear subtitle display {}",
                        if enabled { "on" } else { "off" }
                    ),
                );
            }
            if setup_key.pressed(settings.settings_hotkey, key, modifiers, active) {
                let setup = directory.join("HearClear-Setup.exe");
                if let Err(error) = Command::new(setup).spawn() {
                    record(log, &format!("Could not open HearClear setup: {error}"));
                }
            }
            for (index, channel) in Channel::ALL.into_iter().enumerate() {
                if channel_keys[index].pressed(channel_hotkeys[index], key, modifiers, active) {
                    if !enabled {
                        visible_channels = Channels::HIDDEN;
                        enabled = true;
                    }
                    let now_on = visible_channels.toggle(channel);
                    if now_on {
                        // A channel disabled by default may still be opened for this session.
                        controls.enable_channel(channel);
                    }
                    record(
                        log,
                        &format!(
                            "HearClear channel {} display {}",
                            channel.id(),
                            if now_on { "on" } else { "off" }
                        ),
                    );
                    let name = channel_display_name(channel, &settings);
                    let state = if visible_channels.enabled(channel) {
                        "开"
                    } else {
                        "关"
                    };
                    toast_text = toast_line(
                        &settings,
                        name,
                        state,
                        channel_hotkeys[index].as_ref().map(ToString::to_string),
                    );
                    toast_until = Some(now + Duration::from_millis(1200));
                    toast_dirty = true;
                }
            }

            let mut hud = shared.lock().map(|value| value.clone()).unwrap_or_default();
            let active_bounds = foreground.filter(|_| enabled);
            if let Some(lyrics) = hud.lyrics.as_ref().filter(|_| visible_channels.music) {
                for channel in [Channel::Radio, Channel::Npc] {
                    let index = channel as usize;
                    if hud.captions[index]
                        .as_ref()
                        .is_some_and(|caption| lyric_duplicate(lyrics, caption))
                    {
                        hud.captions[index] = None;
                    }
                    hud.companions[index].retain(|caption| !lyric_duplicate(lyrics, caption));
                    hud.secondary[index].retain(|caption| !lyric_duplicate(lyrics, caption));
                }
            }
            let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout.as_ref());
            // 关掉动态效果（或系统禁用动画）时不做滑动和逐字扫亮；
            // 单行与多行模式都按逐字进度绘制，多行另外带换句滑动。
            let animate = allow_motion && !settings.steady_lyrics;
            let tick = self.lyrics.update(now, hud.lyrics, lyrics_mode, animate);
            let radio_showing = hud.captions[Channel::Radio as usize].is_some()
                || !hud.companions[Channel::Radio as usize].is_empty();
            let lyrics_showing = self.lyrics.visible(lyrics_mode);
            // NPC 只在自己面板和正在显示的电台/歌词面板真的重叠时才收起：自定义
            // 布局里几个面板各在各的位置，开着音乐时 NPC 也该照常显示。
            let hide_npc = foreground.is_some_and(|viewport| {
                let size = [viewport[2], viewport[3]];
                let npc = HudPanel::place(Module::Npc, size, &settings, layout.as_ref()).bounds;
                (radio_showing
                    && panels_overlap(
                        npc,
                        HudPanel::place(Module::Dialogue, size, &settings, layout.as_ref())
                            .bounds,
                    ))
                    || (lyrics_showing
                        && panels_overlap(
                            npc,
                            HudPanel::place(Module::Lyrics, size, &settings, layout.as_ref())
                                .bounds,
                        ))
            });
            if hide_npc {
                hud.captions[Channel::Npc as usize] = None;
                hud.companions[Channel::Npc as usize].clear();
                hud.secondary[Channel::Npc as usize].clear();
            }
            let police_mode = settings.subtitle_styles.police_display;
            let recent = settings.subtitle_styles.police_feed == PoliceFeedMode::Recent;
            let has_caption = |channel: Channel| {
                hud.captions[channel as usize].is_some()
                    || !hud.companions[channel as usize].is_empty()
            };
            let card_style = settings.subtitle_styles.police_card_style;
            let displays = Channel::ALL.map(|channel| settings.channel_display(channel));
            let police_font = settings.subtitle_styles.blocks.police_status.font_family();
            let radio_font = settings.subtitle_styles.blocks.police_radio.font_family();
            let status_look = upstream_status_look(&settings);
            let radio_look = upstream_radio_look(&settings);
            // 上游引擎按 1080p 设计坐标排版；字间距传设置原值（设计像素），
            // 由状态卡/字幕条按各自视口缩放换算成物理像素。
            let status_spacing = settings.subtitle_styles.blocks.police_status.letter_spacing;
            let radio_spacing = settings.subtitle_styles.blocks.police_radio.letter_spacing;
            let radio_on = visible_channels.police && police_mode.shows_radio();
            let card_enabled = visible_channels.police && police_mode.shows_card();
            // 上游 `visibleCaptionInputs`：当前在屏的警频句子都交给状态卡，
            // 让部署/增援提示按字幕停留时间延长（QML updateDeploymentHolds）。
            let mut police_audio_ids: Vec<String> = Vec::new();
            for entry in hud.police_broadcasts.iter() {
                if now >= entry.show_until {
                    continue;
                }
                let age = now
                    .saturating_duration_since(entry.arrived_at)
                    .as_secs_f64();
                let reading = crate::police_feed::reading_seconds(&entry.broadcast.caption);
                if age >= reading + 0.45 {
                    continue;
                }
                let id = entry.broadcast.caption.audio_id.trim();
                if !id.is_empty() && !police_audio_ids.iter().any(|known| known == id) {
                    police_audio_ids.push(id.to_owned());
                }
            }
            let police_caption = hud.captions[Channel::Police as usize].as_ref();
            for line in police_caption
                .into_iter()
                .chain(hud.companions[Channel::Police as usize].iter())
            {
                let id = line.audio_id.trim();
                if !id.is_empty() && !police_audio_ids.iter().any(|known| known == id) {
                    police_audio_ids.push(id.to_owned());
                }
            }
            if card_style == PoliceCardStyle::Upstream && !self.police_card.upstream_mode {
                self.police_card.abandon_card();
            }
            // 状态卡先推进：字幕条过滤 `boardAssetIds` 需要本帧确切在屏的芯片/通报。
            let upstream_frame =
                if card_style == PoliceCardStyle::Upstream && active_bounds.is_some() {
                    self.police_card.upstream_update(
                        hud.police_upstream.as_deref(),
                        police_font,
                        &status_look,
                        status_spacing,
                        hud.audio_clock,
                        !allow_motion,
                        self.police_card.upstream_caption_hint,
                        card_enabled,
                        &police_audio_ids,
                        now,
                    )
                } else {
                    None
                };
            // 以本帧真正推进出来的状态卡帧为准：卡被隐藏（透明度为 0、
            // 无内容或尚无活动面板）时，不能再让字幕条以为卡挡在下面。
            let upstream_status_shown =
                card_enabled && upstream_frame.as_ref().is_some_and(|frame| frame.visible);
            let upstream_board_asset_ids: Vec<String> = if upstream_status_shown {
                self.police_card.upstream_board_asset_ids()
            } else {
                Vec::new()
            };
            // 上游 Veyra 警频不按 HearClear 的「显示条数」截断：上游算法本身会同时
            // 产出主/副两条并发警频（police_sequence step_many 的 joint 匹配），
            // 字幕栈按上游规则最多保留三条物理行，这里只传栈容量。
            let upstream_items = if card_style == PoliceCardStyle::Upstream && radio_on {
                upstream::items_from_feed_with(
                    hud.police_broadcasts.iter(),
                    now,
                    displays[Channel::Police as usize],
                    settings.subtitle_styles.upstream_feed_limit(),
                    hud.police_upstream.as_deref(),
                    &upstream_board_asset_ids,
                    upstream_status_shown,
                    hud.audio_clock,
                )
            } else {
                Vec::new()
            };
            let police_caption_visible = match card_style {
                PoliceCardStyle::Upstream => radio_on && !upstream_items.is_empty(),
                PoliceCardStyle::Persistent => radio_on && has_caption(Channel::Police),
            };
            if card_style == PoliceCardStyle::Upstream {
                self.police_card.upstream_caption_hint = police_caption_visible;
            }
            let active = [
                visible_channels.radio && has_caption(Channel::Radio),
                visible_channels.music && self.lyrics.visible(lyrics_mode),
                visible_channels.npc && has_caption(Channel::Npc),
                radio_on
                    && match card_style {
                        PoliceCardStyle::Upstream => !upstream_items.is_empty(),
                        PoliceCardStyle::Persistent => {
                            if recent {
                                hud.police_broadcasts
                                    .iter()
                                    .any(|entry| now < entry.show_until)
                            } else {
                                has_caption(Channel::Police)
                            }
                        }
                    },
                visible_channels.police
                    && police_mode.shows_card()
                    && match card_style {
                        PoliceCardStyle::Persistent => hud.police.is_some(),
                        PoliceCardStyle::Upstream => hud.police_upstream.is_some(),
                    },
            ];
            let [radio_panel, lyrics_panel, npc_panel, broadcast_panel, card_panel] = active_bounds
                .map(|viewport| {
                    let native_subtitles = super::game_audio::native_subtitles();
                    let inputs = LayoutInputs {
                        viewport,
                        visible: active,
                        native_subtitles,
                    };
                    if last_layout
                        .as_ref()
                        .is_none_or(|(previous, _)| *previous != inputs)
                    {
                        let panels = compose_panels_with_subtitles(
                            viewport,
                            &settings,
                            layout.as_ref(),
                            active,
                            native_subtitles,
                        );
                        last_layout = Some((inputs, panels));
                    }
                    last_layout
                        .as_ref()
                        .map_or_else(PanelLayout::default, |(_, panels)| *panels)
                })
                .unwrap_or_default();
            // 上游外观先画状态卡：字幕条要按这一帧的卡片/通报高度叠在下方。
            if card_style == PoliceCardStyle::Upstream {
                self.police_card.upstream_present(
                    upstream_frame,
                    card_panel,
                    active_bounds,
                    police_font,
                    status_spacing,
                );
            }
            // 状态卡/通报仍在校验退场时，旧面板位置由 CardWindow 保留；
            // 只要警频与它同锚点，字幕条就继续跟随退场中的高度与 8px 间隔。
            let stacked_card =
                broadcast_panel
                    .or_else(|| self.windows[2].panel)
                    .and_then(|radio| {
                        self.police_card
                            .upstream_stack
                            .filter(|(_, _, origin)| *origin == [radio.bounds[0], radio.bounds[1]])
                            .map(|(height, shown, _)| (height, shown))
                    });
            // 诊断：这一帧要画的电台字幕（`hud.captions[0]` 随后会被 `take()` 走）。
            let radio_caption = hud.captions[Channel::Radio as usize].clone();
            for ((channel, module, panel), window) in [
                (Channel::Radio, Module::Dialogue, radio_panel),
                (Channel::Npc, Module::Npc, npc_panel),
                (Channel::Police, Module::PoliceRadio, broadcast_panel),
            ]
            .into_iter()
            .zip(&mut self.windows)
            {
                let index = channel as usize;
                let family = settings.subtitle_styles.blocks.get(module).font_family();
                let modified = last_displays[index] != displays[index];
                if channel == Channel::Police && card_style == PoliceCardStyle::Upstream {
                    // 面板贴屏幕哪一边：在视口右半边就贴右边缘向左展开。
                    let anchor_right = match (panel, active_bounds) {
                        (Some(panel), Some([x, _, width, _])) => {
                            panel.bounds[0] + panel.bounds[2] / 2 >= x + width / 2
                        }
                        _ => false,
                    };
                    window.upstream_captions(
                        &upstream_items,
                        panel,
                        active_bounds,
                        radio_font,
                        &radio_look,
                        radio_spacing,
                        !allow_motion,
                        anchor_right,
                        stacked_card,
                        now,
                    );
                } else if channel == Channel::Police && recent {
                    let broadcasts = hud
                        .police_broadcasts
                        .iter()
                        .filter(|entry| panel.is_some() && now < entry.show_until)
                        .take(usize::from(settings.subtitle_styles.recent_police_lines()))
                        .cloned()
                        .collect();
                    // 面板贴屏幕哪一边：在视口右半边就贴右边缘向左展开。
                    let anchor_right = match (panel, active_bounds) {
                        (Some(panel), Some([x, _, width, _])) => {
                            panel.bounds[0] + panel.bounds[2] / 2 >= x + width / 2
                        }
                        _ => true,
                    };
                    window.broadcasts(
                        broadcasts,
                        panel,
                        family,
                        displays[index],
                        modified,
                        allow_motion,
                        anchor_right,
                        now,
                    );
                } else {
                    window.caption(
                        hud.captions[index].take(),
                        std::mem::take(&mut hud.secondary[index]),
                        std::mem::take(&mut hud.companions[index]),
                        std::mem::take(&mut hud.numbers[index]),
                        panel,
                        family,
                        displays[index],
                        modified,
                        module,
                        animate,
                        now,
                    );
                }
            }
            // 诊断：电台字幕每换一句记一行（时间轴、文本、面板位置），窗口显隐翻转也记。
            // 排查「日志里 radio caption matched 了、屏幕上却没有」时，对照这里就能分清是
            // 没送到 HUD、面板没排出来，还是窗口没上屏。
            {
                let key = radio_caption.as_ref().map(|caption| {
                    (
                        caption.audio_id.clone(),
                        (caption.cue.start * 100.0).round() as i64,
                    )
                });
                if key != last_radio_caption_key {
                    last_radio_caption_key = key;
                    if let Some(caption) = &radio_caption {
                        let selected = caption_layout::select(
                            displays[Channel::Radio as usize],
                            &caption.cue.source,
                            &caption.cue.translation,
                        );
                        let excerpt: String = selected.primary.chars().take(24).collect();
                        record(
                            log,
                            &format!(
                                "HUD radio caption: cue={:.2}-{:.2}s text={excerpt:?} panel={:?}",
                                caption.cue.start,
                                caption.cue.end,
                                radio_panel.map(|panel| panel.bounds),
                            ),
                        );
                    } else {
                        record(log, "HUD radio caption: cleared");
                    }
                }
                if self.windows[0].visible != last_radio_window_visible {
                    last_radio_window_visible = self.windows[0].visible;
                    record(
                        log,
                        &format!(
                            "HUD radio window {}",
                            if last_radio_window_visible {
                                "shown"
                            } else {
                                "hidden"
                            }
                        ),
                    );
                }
            }
            let review_window = card_review_window(settings.subtitle_styles.police_idle_seconds());
            // 重大事件只有一个提醒来源：卡内标题下的 Event 行（需求 §9、V3 §401）。
            // 以前这里还有一个 `police_alert` 独立窗口，把同一行当卡头标题再画一次；
            // 它的横幅正好压在卡标题行上（banner y=154..242 对卡标题行 y=152..182），
            // 于是屏幕上同时出现两个标题。现在不再画第二个视图：事件行留在卡里，
            // 按 6.5 秒满亮 → 淡出 → 30 秒隐藏走完生命周期，卡只由 `Stream::reset` 清掉。
            if card_style == PoliceCardStyle::Persistent {
                if self.police_card.upstream_mode {
                    self.police_card.abandon_upstream();
                }
                self.police_card
                    .card(hud.police, card_panel, police_font, now, review_window);
            }
            let view = &mut self.lyrics;
            let index = Channel::Music as usize;
            self.lyrics_window.render(
                lyrics_panel.filter(|_| view.visible(lyrics_mode)),
                settings.subtitle_styles.blocks.lyrics.font_family(),
                tick || last_displays[index] != displays[index]
                    || last_lyrics_mode != Some(lyrics_mode)
                    || last_lyric_animation != animate,
                |surface, style| {
                    view.draw(surface, style, displays[index], lyrics_mode, now, animate)
                },
            );
            // 快捷键提示：左上角短暂显示当前频道开/关，1.2 秒后自动收起。
            if toast_until.is_some_and(|until| now < until) {
                let panel = toast_panel(&settings, toast_text.chars().count());
                let text = encode(&toast_text);
                let family = settings
                    .subtitle_styles
                    .blocks
                    .dialogue
                    .font_family()
                    .to_owned();
                self.toast.render_content(
                    Some(panel),
                    &family,
                    toast_dirty,
                    |_, style| style.bounds[3],
                    |surface, style| {
                        let [l, t, r, b] = style.bounds;
                        surface.fill_rect([l, t, r, b], [22, 27, 35], 222);
                        surface.text(
                            &text,
                            [l + 14, t, r - 14, b],
                            style.font_size,
                            false,
                            LEFT | SINGLE | MIDDLE,
                            [255, 255, 255, 240],
                        );
                    },
                );
                toast_dirty = false;
            } else if toast_until.is_some() {
                self.toast
                    .render_content(None, "", true, |_, _| 0, |_, _| {});
                toast_until = None;
                toast_dirty = false;
            }
            // 设备丢失：可恢复的先重建共享设备，致命的退回 GDI。
            self.handle_gpu_faults(Instant::now(), log, &mut rebuild_limiter, rebuild_clock);
            let any_presented = self.windows.iter().any(|window| window.frame_presented)
                || self.police_card.frame_presented
                || self.lyrics_window.frame_presented
                || self.toast.frame_presented;
            let any_deferred = self.windows.iter().any(|window| window.frame_deferred)
                || self.police_card.frame_deferred
                || self.lyrics_window.frame_deferred
                || self.toast.frame_deferred;
            if refresh {
                if let Some(report) = &mut report {
                    let display = HudStatus {
                        master_on: enabled,
                        switches: visible_channels,
                        foreground: foreground.is_some(),
                        visible: Channels {
                            radio: self.windows[0].visible,
                            music: self.lyrics_window.visible,
                            npc: self.windows[1].visible,
                            police: self.windows[2].visible || self.police_card.visible,
                        },
                    };
                    let viewport = foreground.map(|[_, _, w, h]| [w, h]).or(report.viewport);
                    // 游戏内探针的结果也写进状态文件：设置程序据此显示
                    // 「上次在游戏里真的连上了没有」，而不只是看文件在不在。
                    let game_data = crate::game_data_state::snapshot();
                    let previous = (
                        report.channels,
                        report.details.clone(),
                        report.loaded.clone(),
                        report.hud,
                        report.viewport,
                        report.game_data.clone(),
                    );
                    let updated = (
                        hud.status,
                        hud.detail.clone(),
                        hud.loaded.clone(),
                        Some(display),
                        viewport,
                        game_data,
                    );
                    if previous != updated {
                        report.channels = updated.0;
                        report.details = updated.1;
                        report.loaded = updated.2;
                        report.hud = updated.3;
                        report.viewport = updated.4;
                        report.game_data = updated.5;
                        if let Err(error) = report.write(directory) {
                            report.channels = previous.0;
                            report.details = previous.1;
                            report.loaded = previous.2;
                            report.hud = previous.3;
                            report.viewport = previous.4;
                            report.game_data = previous.5;
                            record(
                                log,
                                &format!("HearClear status could not be saved: {error}"),
                            );
                        }
                    }
                }
            }
            last_displays = displays;
            last_lyrics_mode = Some(lyrics_mode);
            last_lyric_animation = animate;
            // 帧耗时分段统计：到汇总周期就写一条 hud.frame_timing 事件。
            let total_ns = super::frame_timing::finish_frame();
            let commit_ns = pacer.commit_period_ns();
            governor.observe(total_ns, commit_ns);
            let gpu_present = self.gpu_presenting();
            // 降级第 2 级：重绘频率降到约 30fps（每帧多等几个合成周期）。
            let extra = governor.extra_waits(commit_ns);
            // 这一帧要不要画：有内容变化或动画在跑才画；上一帧没提交成功就重试。
            let activity = crate::present_policy::FrameActivity {
                content_changed: any_presented,
                animating: crate::present_policy::animation_running(
                    self.time_animation_active(),
                    self.animation_settlement_pending(),
                ),
                present_deferred: any_deferred,
            };
            let action = crate::present_policy::frame_action(activity);
            let deferred = matches!(action, crate::present_policy::FrameAction::Retry);
            if gpu_present {
                // GPU 路径：Present 不阻塞，节拍由刷新率相位控制。
                let presented_at = any_presented.then(Instant::now);
                pacer.wait_gpu(presented_at, deferred, extra);
            } else {
                pacer.wait_cpu();
                for _ in 0..extra {
                    pacer.wait_cpu();
                }
            }
        }
    }
}

fn channel_display_name(channel: Channel, settings: &Settings) -> &'static str {
    use crate::caption_layout::LabelLocale::{En, Ko, Ru, ZhHans, ZhHant};
    let locale = crate::caption_layout::LabelLocale::from_language(&settings.language);
    match (locale, channel) {
        (ZhHans, Channel::Radio) => "电台与播客",
        (ZhHans, Channel::Music) => "音乐歌词",
        (ZhHans, Channel::Npc) => "NPC 对白",
        (ZhHans, Channel::Police) => "警频播报",
        (ZhHant, Channel::Radio) => "電台與播客",
        (ZhHant, Channel::Music) => "音樂歌詞",
        (ZhHant, Channel::Npc) => "NPC 對白",
        (ZhHant, Channel::Police) => "警頻播報",
        (En | Ko | Ru, Channel::Radio) => "Radio",
        (En | Ko | Ru, Channel::Music) => "Music",
        (En | Ko | Ru, Channel::Npc) => "NPC",
        (En | Ko | Ru, Channel::Police) => "Police",
    }
}

fn all_subtitles_name(settings: &Settings) -> &'static str {
    match crate::caption_layout::LabelLocale::from_language(&settings.language) {
        crate::caption_layout::LabelLocale::En => "All subtitles",
        _ => "全部字幕",
    }
}

fn toast_line(settings: &Settings, name: &str, state: &str, hotkey: Option<String>) -> String {
    let line = match crate::caption_layout::LabelLocale::from_language(&settings.language) {
        crate::caption_layout::LabelLocale::En => {
            let state = match state {
                "开" => "on",
                "关" => "off",
                other => other,
            };
            format!("{name}: {state}")
        }
        crate::caption_layout::LabelLocale::ZhHant => format!("{name}：{state}"),
        _ => format!("{name}：{state}"),
    };
    match hotkey {
        Some(key) => format!("{line}  {key}"),
        None => line,
    }
}

fn toast_panel(settings: &Settings, chars: usize) -> HudPanel {
    let width = ((chars as i32 + 6) * 19).clamp(180, 640);
    let mut panel = HudPanel::place(Module::Dialogue, [width, 48], settings, None);
    panel.bounds = [20, 20, width, 48];
    panel.font_size = 18;
    panel.prefix_size = 18;
    panel.secondary_size = 14;
    panel.letter_spacing = 0;
    panel.fit_text = false;
    panel.top_inset = Some(0);
    panel.paint.prefix.opacity = 0;
    panel.paint.body.color = Some([255, 255, 255]);
    panel.paint.body.opacity = 100;
    panel
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn reload_layout(path: Option<&Path>, log: &Path) -> Option<HudLayout> {
    let path = path?;
    match HudLayout::read(path) {
        Ok(Some(layout)) => {
            record(log, &format!("HUD layout loaded from {}", path.display()));
            Some(layout)
        }
        Ok(None) => {
            record(
                log,
                &format!("HUD layout file unavailable: {}", path.display()),
            );
            None
        }
        Err(error) => {
            record(
                log,
                &format!("HUD layout {} rejected: {error}", path.display()),
            );
            None
        }
    }
}

/// 当前前台窗口是不是游戏进程的窗口（游戏窗口被兼容层/分辨率切换重建后，
/// 这里返回的是新句柄）。
fn foreground_window(pid: u32) -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 {
        return None;
    }
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    (owner == pid).then_some(hwnd)
}

/// 窗口客户区在屏幕上的矩形；最小化、拿不到客户区或太小（< 320×200）时返回 None。
fn client_bounds(hwnd: HWND) -> Option<[i32; 4]> {
    if unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let mut rect: RECT = unsafe { zeroed() };
    let mut origin = POINT { x: 0, y: 0 };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0
        || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
    {
        return None;
    }
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    (width >= 320 && height >= 200).then_some([origin.x, origin.y, width, height])
}

/// 游戏进程可见顶层窗口里面积最大的那个的客户区（排除我们自己的字幕覆盖层）。
///
/// 只在「前台窗口属于游戏进程、但客户区不可用」（兼容层/全屏切换遗留的辅助窗口
/// 或 0 尺寸窗口）时兜底用；游戏最小化时所有窗口都不可用，仍返回 None（后台
/// 不显示 HUD）。以前这种情况下 `foreground_bounds` 一直返回 None，HUD 整块
/// 消失到重启游戏为止。
fn main_game_window_bounds(pid: u32) -> Option<[i32; 4]> {
    struct Search {
        pid: u32,
        best: Option<([i32; 4], i64)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if owner != search.pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if length > 0
            && "HearClearCaptionOverlay"
                .encode_utf16()
                .eq(class[..length as usize].iter().copied())
        {
            return 1;
        }
        if let Some(bounds) = client_bounds(hwnd) {
            let area = i64::from(bounds[2]) * i64::from(bounds[3]);
            if search.best.is_none_or(|(_, best)| area > best) {
                search.best = Some((bounds, area));
            }
        }
        1
    }
    let mut search = Search { pid, best: None };
    unsafe { EnumWindows(Some(visit), (&mut search as *mut Search) as LPARAM) };
    search.best.map(|(bounds, _)| bounds)
}

fn foreground_bounds(pid: u32) -> Option<[i32; 4]> {
    let hwnd = foreground_window(pid)?;
    client_bounds(hwnd).or_else(|| main_game_window_bounds(pid))
}

/// 前台不可用时写进日志的原因：哪个窗口在前台、是不是游戏自己的窗口、最小化了
/// 还是客户区太小——和 `HUD foreground unavailable` 一行配合定位。
fn foreground_reason(pid: u32) -> String {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 {
        return "no foreground window".into();
    }
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    if owner != pid {
        return format!("foreground window belongs to another process (pid {owner})");
    }
    let iconic = unsafe { IsIconic(hwnd) } != 0;
    let mut rect: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut rect) };
    format!(
        "game window hwnd=0x{:X} iconic={iconic} client={}x{}",
        hwnd as usize,
        rect.right - rect.left,
        rect.bottom - rect.top
    )
}

fn motion_enabled() -> bool {
    let mut enabled = 1i32;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || enabled != 0
}

fn lyric_duplicate(lyrics: &crate::radio::Lyrics, caption: &Caption) -> bool {
    fn key(value: &str) -> String {
        value
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .take(250)
            .collect()
    }
    if !lyrics.show_neighbors {
        return false;
    }
    let variants = [lyrics.prev, Some(lyrics.index), lyrics.next]
        .into_iter()
        .flatten()
        .filter_map(|index| lyrics.song.cues.get(index))
        .flat_map(|cue| [&cue.source, &cue.translation]);
    let caption = [key(&caption.cue.source), key(&caption.cue.translation)];
    variants
        .map(|lyric| key(lyric))
        .any(|lyric| lyric.chars().count() >= 6 && caption.contains(&lyric))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCHITTEST {
        return HTTRANSPARENT as isize;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn encode(text: &str) -> Vec<u16> {
    text.trim().encode_utf16().collect()
}

fn caption_edge(font: i32) -> i32 {
    (font / 3).max(4)
}

/// 位置预览里按缩放千分比换算像素值（游戏内 `permille == 1000` 时原样返回）。
fn preview_scaled_px(value: i32, permille: i32) -> i32 {
    if permille == 1000 {
        return value;
    }
    let scaled = (i64::from(value) * i64::from(permille.max(1)) + 500) / 1000;
    scaled.max(1).min(i64::from(i32::MAX)) as i32
}

/// 字幕块左右留白：游戏内按实际字号算；位置预览按缩放前的字号算再等比缩放，
/// 这样缩略图里的留白与游戏同一框高成同一比例，不会因为字号变小被 4px 下限撑大。
fn panel_edge(style: &HudPanel) -> i32 {
    if style.preview_scale_permille == 1000 {
        caption_edge(style.font_size)
    } else {
        preview_scaled_px(
            caption_edge(style.design_font_size.max(1)),
            style.preview_scale_permille,
        )
    }
}

/// 顶部留白的下限（游戏内 3px，预览按同一比例缩放）。
fn panel_top_min(style: &HudPanel) -> i32 {
    if style.preview_scale_permille == 1000 {
        3
    } else {
        preview_scaled_px(3, style.preview_scale_permille)
    }
}

/// 字幕块顶部留白，与游戏内 `top_inset.unwrap_or(edge).max(3)` 同口径。
fn panel_top_inset(style: &HudPanel) -> i32 {
    style
        .top_inset
        .unwrap_or_else(|| panel_edge(style))
        .max(panel_top_min(style))
}

/// 副行（原文）字号：游戏内按 `(font*4/5).max(9)`；位置预览等比缩放时不再套
/// 未缩放的 9px 下限，否则缩略图里的原文行会比游戏里相对更大。
fn panel_original_size(style: &HudPanel, font_size: i32) -> i32 {
    if style.preview_scale_permille == 1000 {
        (font_size * 4 / 5).max(9).min(font_size)
    } else {
        (font_size * 4 / 5).max(1).min(font_size)
    }
}

/// 上游 `lineRatio = FontMetrics.height / 100`：用当前字体 100px 单行行高量出。
fn caption_line_ratio(surface: &mut Surface) -> f32 {
    let probe = [0x4E2Du16];
    (surface.measure(&probe, 1000, 100, false, SINGLE) as f32 / 100.0).max(0.1)
}

/// 经典字幕一帧的排版：当前句固定在最后（最下面），历史旧句往上按由近到远排列。
///
/// 每块用 `DialogueRows::measure` 量体（不缩字号），再用 `stacked_blocks_that_fit`
/// 按「块高 + `edge` 间距累加 ≤ 字幕带可用高度」决定能显示几块；放不下的最旧行不画。
/// 可用高度与 `DialogueRows::measure` 同口径（`band_height - edge - max(top_inset, 3)`），
/// 这样选中的块不会把面板撑高、画到字幕带外。
/// 返回从上到下的绘制顺序，以及每块是否为历史旧句。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogueTier {
    Current,
    /// 正在说话的其他对话组（满亮）。
    Secondary,
    /// 其他对话组里已经说完的上一句（压暗）。
    SecondaryDim,
    /// 主对话历史旧句（其他频道保持 75% 亮度）。
    History,
    /// 主对话上一句但那个说话人还在说（点亮）。
    HistoryActive,
    /// 主对话上一句且已经说完（NPC 用 56% 亮度）。
    HistoryDim,
}

impl DialogueTier {
    fn is_other(self) -> bool {
        matches!(self, Self::Secondary | Self::SecondaryDim)
    }
}

/// 对话淡入参数：`since` 是每句第一次出现的时刻；关闭动效时全部返回 255。
struct DialogueFade<'a> {
    since: &'a [(u64, Instant)],
    tone_since: &'a [(u64, Instant, u8, u8)],
    now: Instant,
    animate: bool,
}

/// 对话句从当前句/正在说变成上一句/说完时的亮度过渡时长。
const DIALOGUE_TONE_DURATION: Duration = Duration::from_millis(180);

fn blend_tone((_, started, from, to): (u64, Instant, u8, u8), now: Instant) -> u8 {
    let elapsed = now.saturating_duration_since(started);
    if elapsed >= DIALOGUE_TONE_DURATION {
        return to;
    }
    let progress = ui_motion::ease_out_cubic(
        elapsed.as_secs_f32() / DIALOGUE_TONE_DURATION.as_secs_f32(),
    );
    (f32::from(from) + (f32::from(to) - f32::from(from)) * progress)
        .round()
        .clamp(0.0, 255.0) as u8
}

impl DialogueFade<'_> {
    fn none() -> Self {
        Self {
            since: &[],
            tone_since: &[],
            now: Instant::now(),
            animate: false,
        }
    }

    fn alpha(&self, caption: &Caption) -> u8 {
        if !self.animate {
            return 255;
        }
        self.since
            .iter()
            .find(|(key, _)| *key == dialogue_key(caption))
            .map_or(255, |(_, started)| {
                let elapsed = self.now.saturating_duration_since(*started);
                ui_motion::alpha(ui_motion::fade_in(
                    elapsed.as_secs_f32() / DIALOGUE_FADE_IN.as_secs_f32(),
                ))
            })
    }

    /// 按当前亮度过渡计算这句的基础亮度（再乘淡入系数）。
    fn tone(&self, caption: &Caption, target: u8) -> u8 {
        if !self.animate {
            return target;
        }
        let key = dialogue_key(caption);
        self.tone_since
            .iter()
            .find(|(known, ..)| *known == key)
            .map_or(target, |record| blend_tone(*record, self.now))
    }

    fn combined(&self, caption: &Caption, target: u8) -> u8 {
        let tone = u16::from(self.tone(caption, target));
        let fade = u16::from(self.alpha(caption));
        ((tone * fade + 127) / 255) as u8
    }
}

/// 一句字幕的显示身份：同一句原地更新（预测纠正、重复命中）key 不变。
fn dialogue_key(caption: &Caption) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    caption.audio_id.hash(&mut hasher);
    caption.cue.start.to_bits().hash(&mut hasher);
    caption.cue.source.hash(&mut hasher);
    caption.cue.translation.hash(&mut hasher);
    caption.cue.speaker.hash(&mut hasher);
    // 故意不算 `predicted`：预测句被音频确认是同一句原地换字（去掉「推测」），
    // 身份不变才不会先淡出再淡入/从下面重新滑进来。
    hasher.finish()
}

/// 对话块上方的小标题：其他对话组 / 主对话，并带上被高度裁掉的活跃人数。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogueHeader {
    None,
    Other(u8),
    Main(u8),
}

impl DialogueHeader {
    fn is_some(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// 一组字幕块：文字行、层级、淡入系数、上方标题、显示身份。
type DialogueBlock = (DialogueRows, DialogueTier, u8, DialogueHeader, u64);

/// 覆盖层最近一帧实际画出的 NPC 对话统计（组数、句数、因高度隐藏的活跃句数），
/// 供诊断日志读取。
static NPC_DISPLAY_STATS: [AtomicU32; 3] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
/// 其他对话组各自实际显示的句数（按由近到远，最多 3 组）。
static NPC_GROUP_SHOWN: [AtomicU32; 3] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];

pub(crate) fn npc_display_stats() -> (u32, u32, u32, [u32; 3]) {
    (
        NPC_DISPLAY_STATS[0].load(Ordering::Relaxed),
        NPC_DISPLAY_STATS[1].load(Ordering::Relaxed),
        NPC_DISPLAY_STATS[2].load(Ordering::Relaxed),
        [
            NPC_GROUP_SHOWN[0].load(Ordering::Relaxed),
            NPC_GROUP_SHOWN[1].load(Ordering::Relaxed),
            NPC_GROUP_SHOWN[2].load(Ordering::Relaxed),
        ],
    )
}

pub(crate) fn reset_npc_display_stats() {
    for stat in NPC_DISPLAY_STATS.iter().chain(NPC_GROUP_SHOWN.iter()) {
        stat.store(0, Ordering::Relaxed);
    }
}

fn dialogue_blocks(
    surface: &mut Surface,
    style: HudPanel,
    caption: Option<&Caption>,
    secondary: &[Caption],
    companions: &[Caption],
    numbers: &CaptionNumbers,
    display: Display,
    kind: Module,
    fade: &DialogueFade<'_>,
) -> Vec<DialogueBlock> {
    let edge = panel_edge(&style);
    let band_height = style.bounds[3].max(1);
    let available = (band_height - edge - panel_top_inset(&style)).max(1);
    // 其他对话组和主对话之间要画一条分隔线，先给它留出高度。
    let available_blocks = if secondary.is_empty() {
        available
    } else {
        (available - DIVIDER_HEIGHT).max(1)
    };
    let current = caption
        .map(|caption| {
            (
                DialogueRows::measure(
                    surface,
                    caption,
                    display,
                    kind,
                    style,
                    numbers.current,
                ),
                // 当前句从下方滑入时直接满亮，不从 0 淡入：字一露出来就是清楚的。
                fade.tone(caption, 255),
                dialogue_key(caption),
            )
        })
        .filter(|(rows, _, _)| rows.height() > 0);

    // 其他对话组：近组在前；组内先反过来排成最新句→最旧句，按高度取前几句时
    // 优先保住最新/正在说的句子，绘制时再倒回开口顺序。
    let group_sizes: Vec<usize> = if secondary.is_empty() {
        Vec::new()
    } else if numbers.secondary_groups.iter().sum::<usize>() == secondary.len() {
        numbers.secondary_groups.clone()
    } else {
        vec![secondary.len()]
    };
    struct SecondaryRow {
        rows: DialogueRows,
        active: bool,
        alpha: u8,
        key: u64,
    }
    let mut secondary_groups: Vec<Vec<SecondaryRow>> = Vec::new();
    let mut offset = 0usize;
    for size in group_sizes {
        let mut group = Vec::new();
        for index in offset..(offset + size).min(secondary.len()) {
            let rows = DialogueRows::measure(
                surface,
                &secondary[index],
                display,
                kind,
                style,
                numbers.secondary.get(index).copied().flatten(),
            );
            if rows.height() > 0 {
                let active = numbers.secondary_active.get(index).copied().unwrap_or(true);
                group.push(SecondaryRow {
                    rows,
                    active,
                    alpha: fade.combined(&secondary[index], if active { SECONDARY_ALPHA } else { DIM_ALPHA }),
                    key: dialogue_key(&secondary[index]),
                });
            }
        }
        if !group.is_empty() {
            group.reverse();
            secondary_groups.push(group);
        }
        offset += size;
    }

    let history: Vec<(DialogueRows, bool, u8, u64)> = companions
        .iter()
        .enumerate()
        .map(|(index, companion)| {
            let active = numbers.companions_active.get(index).copied().unwrap_or(false);
            let target = if active {
                255
            } else if kind == Module::Npc {
                DIM_ALPHA
            } else {
                caption_layout::history_alpha()
            };
            (
                DialogueRows::measure(
                    surface,
                    companion,
                    display,
                    kind,
                    style,
                    numbers.companions.get(index).copied().flatten(),
                ),
                active,
                fade.combined(companion, target),
                dialogue_key(companion),
            )
        })
        .filter(|(rows, _, _, _)| rows.height() > 0)
        .collect();

    // 放不下时怎么分配高度：
    // - NPC：当前句必保 → 每个可见对话组先保「正在说的句子」（这一组没人说话时
    //   保最新一句当上下文，保证每组都露脸、看得出在聊什么）→ 主对话的上下文
    //   （新的在前）→ 余下高度轮转补给各组补更早的上下文（近组先补）。
    // - 其它模块：当前组（当前句 → 上一句）→ 其他对话组由近到远。
    let mut fitted_heights: Vec<i32> = history.iter().map(|(rows, _, _, _)| rows.height()).collect();
    for group in &secondary_groups {
        for (index, row) in group.iter().enumerate() {
            let header = if index == 0 { GROUP_HEADER_HEIGHT } else { 0 };
            fitted_heights.push(row.rows.height() + header);
        }
    }
    // 主对话被高度裁掉活跃句时要补一行「当前对话 +N 人」，先按带标题的高度重算一次。
    let mut available_for_fit = available_blocks;
    let (take_current, take_history, taken_per_group, main_hidden) = if kind == Module::Npc {
        // 按像素高度分配（不是按句数）：每行高度不同，按高度算才不会溢出面板。
        // 和 `dialogue_stack_height` / `draw_dialogue_stack` 同一口径：块与块
        // 之间还有 `edge` 间距，每组第一行上方带 `GROUP_HEADER_HEIGHT` 小标题——
        // 都要算进预算，不然行选进来了却画到面板外（最下面的当前句会被裁掉）。
        let fit = |budget_blocks: i32| -> (bool, usize, Vec<usize>, u8) {
            let mut budget = budget_blocks.max(1);
            let mut blocks = 0i32;
            let mut taken_per_group: Vec<usize> = vec![0; secondary_groups.len()];
            let mut take_current = false;
            if let Some((rows, _, _)) = current.as_ref() {
                if npc_block_fits(&mut budget, &mut blocks, rows.height(), false, edge) {
                    take_current = true;
                }
            }
            for (index, group) in secondary_groups.iter().enumerate() {
                if group.is_empty() {
                    continue;
                }
                // 组内正在说的句子全保；这一组没人说话时保最新一句当上下文。
                let active = group.iter().filter(|row| row.active).count();
                let want = active.max(1).min(group.len());
                let mut taken = 0usize;
                while taken < want {
                    let header = taken == 0;
                    if !npc_block_fits(
                        &mut budget,
                        &mut blocks,
                        group[taken].rows.height(),
                        header,
                        edge,
                    ) {
                        break;
                    }
                    taken += 1;
                }
                taken_per_group[index] = taken;
            }
            // 主对话的上下文（新的在前）：正在说的同场说话人排在最前。
            let mut take_history = 0usize;
            for (rows, _, _, _) in &history {
                if !npc_block_fits(&mut budget, &mut blocks, rows.height(), false, edge) {
                    break;
                }
                take_history += 1;
            }
            // 余下高度轮转补给各组，补更早的上下文（近组先补）。
            loop {
                let mut progressed = false;
                for (index, group) in secondary_groups.iter().enumerate() {
                    if budget <= 0 {
                        break;
                    }
                    let next = taken_per_group[index];
                    if next >= group.len() {
                        continue;
                    }
                    let header = next == 0;
                    if npc_block_fits(
                        &mut budget,
                        &mut blocks,
                        group[next].rows.height(),
                        header,
                        edge,
                    ) {
                        taken_per_group[index] += 1;
                        progressed = true;
                    }
                }
                if !progressed || budget <= 0 {
                    break;
                }
            }
            let main_hidden = history
                .iter()
                .skip(take_history)
                .filter(|(_, active, _, _)| *active)
                .count()
                .min(255) as u8;
            (take_current, take_history, taken_per_group, main_hidden)
        };
        let (mut take_current, mut take_history, mut taken_per_group, mut main_hidden) =
            fit(available_blocks);
        // 主对话被高度裁掉活跃句时要补一行「当前对话 +N 人」小标题：把标题高度
        // 从预算里扣掉再排一次（和其它模块分支同一做法）。
        if main_hidden > 0
            && (take_history > 0 || take_current)
            && available_blocks > GROUP_HEADER_HEIGHT
        {
            (take_current, take_history, taken_per_group, main_hidden) =
                fit(available_blocks - GROUP_HEADER_HEIGHT);
        }
        (take_current, take_history, taken_per_group, main_hidden)
    } else {
        loop {
            let count = caption_layout::dialogue_blocks_that_fit(
                current.as_ref().map(|(rows, _, _)| rows.height()),
                &fitted_heights,
                edge,
                available_for_fit,
            );
            let mut remaining = count;
            let take_current = remaining > 0 && current.is_some();
            if take_current {
                remaining -= 1;
            }
            let take_history = history.len().min(remaining);
            remaining -= take_history;
            let take_secondary = remaining;

            // 高度有限时先保证每个可见对话组都露出最新一两句（轮转分配，组内
            // 新的在前），再给近组补更早的上下文；不再让最近的组把高度全占掉。
            let mut taken_per_group: Vec<usize> = vec![0; secondary_groups.len()];
            let mut remaining_secondary = take_secondary;
            loop {
                let mut progressed = false;
                for (index, group) in secondary_groups.iter().enumerate() {
                    if remaining_secondary == 0 {
                        break;
                    }
                    if taken_per_group[index] < group.len() {
                        taken_per_group[index] += 1;
                        remaining_secondary -= 1;
                        progressed = true;
                    }
                }
                if !progressed || remaining_secondary == 0 {
                    break;
                }
            }
            let hidden_after = history
                .iter()
                .skip(take_history)
                .filter(|(_, active, _, _)| *active)
                .count();
            let main_hidden = if kind == Module::Npc {
                hidden_after.min(255) as u8
            } else {
                0
            };
            if main_hidden > 0
                && (take_history > 0 || take_current)
                && available_for_fit == available_blocks
                && available_blocks > GROUP_HEADER_HEIGHT
            {
                available_for_fit = available_blocks - GROUP_HEADER_HEIGHT;
                continue;
            }
            break (take_current, take_history, taken_per_group, main_hidden);
        }
    };
    let hidden_secondary: Vec<u8> = secondary_groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            let taken = taken_per_group.get(index).copied().unwrap_or(0);
            group
                .iter()
                .skip(taken)
                .filter(|row| row.active)
                .count()
                .min(255) as u8
        })
        .collect();
    if kind == Module::Npc {
        let shown_groups = taken_per_group.iter().filter(|&&taken| taken > 0).count() as u32;
        let shown_lines = (taken_per_group.iter().sum::<usize>()
            + take_history
            + usize::from(take_current)) as u32;
        let hidden_active =
            hidden_secondary.iter().map(|&count| u32::from(count)).sum::<u32>()
                + u32::from(main_hidden);
        NPC_DISPLAY_STATS[0].store(shown_groups, Ordering::Relaxed);
        NPC_DISPLAY_STATS[1].store(shown_lines, Ordering::Relaxed);
        NPC_DISPLAY_STATS[2].store(hidden_active, Ordering::Relaxed);
        for (slot, count) in taken_per_group.iter().take(3).enumerate() {
            NPC_GROUP_SHOWN[slot].store(*count as u32, Ordering::Relaxed);
        }
        for stat in NPC_GROUP_SHOWN.iter().skip(taken_per_group.len().min(3)) {
            stat.store(0, Ordering::Relaxed);
        }
    }

    // 绘制顺序（从上到下）：远的其他对话组 → … → 近的其他对话组 → 分隔线 →
    // 主对话上一句 → 当前句。每个其他对话组第一行前带组标题。
    let mut ordered: Vec<DialogueBlock> = Vec::new();
    for (group_index, group) in secondary_groups.iter().enumerate().rev() {
        let taken = taken_per_group.get(group_index).copied().unwrap_or(0);
        if taken == 0 {
            continue;
        }
        // group 是「新的在前」；取前 taken 句（最新的），反过来画成旧→新。
        for (position, row) in group[..taken].iter().rev().enumerate() {
            let tier = if row.active {
                DialogueTier::Secondary
            } else {
                DialogueTier::SecondaryDim
            };
            // 组内按开口顺序从旧到新排列；组标题跟着最上面（最早）的一行。
            let header = if position == 0 {
                DialogueHeader::Other(hidden_secondary[group_index])
            } else {
                DialogueHeader::None
            };
            ordered.push((row.rows.clone(), tier, row.alpha, header, row.key));
        }
    }
    let main_header = if main_hidden > 0 && (take_history > 0 || take_current) {
        DialogueHeader::Main(main_hidden)
    } else {
        DialogueHeader::None
    };
    // companions / 上下文一律按「新的在前」传入：先取放得下的最新几句，再翻回
    // 旧→新从上到下画。
    let mut history: Vec<_> = history.into_iter().take(take_history).collect();
    history.reverse();
    for (index, (rows, active, alpha, key)) in history.into_iter().enumerate() {
        let tier = if active {
            DialogueTier::HistoryActive
        } else if kind == Module::Npc {
            DialogueTier::HistoryDim
        } else {
            DialogueTier::History
        };
        let header = if index == 0 { main_header } else { DialogueHeader::None };
        ordered.push((rows, tier, alpha, header, key));
    }
    if take_current {
        if let Some((rows, alpha, key)) = current {
            let header = if take_history == 0 { main_header } else { DialogueHeader::None };
            ordered.push((rows, DialogueTier::Current, alpha, header, key));
        }
    }
    ordered
}

/// 别的对话组和主对话之间那条分隔线的高度。
const DIVIDER_HEIGHT: i32 = 18;
/// 每组其他对话上方「另一场对话」小标题的高度。
const GROUP_HEADER_HEIGHT: i32 = 18;
/// 非当前句（上一句 / 已说完）的亮度：约 56%。
const DIM_ALPHA: u8 = 143;
/// 正在说话的其他对话组行亮度。
const SECONDARY_ALPHA: u8 = 255;

/// 一叠字幕块有没有「其他对话组 → 主对话」的分隔线。
fn blocks_have_divider(blocks: &[DialogueBlock]) -> bool {
    let mut saw_other = false;
    for (_, tier, _, _, _) in blocks {
        if tier.is_other() {
            saw_other = true;
        } else if saw_other {
            return true;
        }
    }
    false
}

/// NPC 分支按像素高度选块时扣掉一块的代价：行高 +（组首行的）小标题 +
/// 与上一块的 `edge` 间距（第一块没有间距）。和 `dialogue_stack_height` /
/// `draw_dialogue_stack` 同一口径。
fn npc_block_fits(
    budget: &mut i32,
    blocks: &mut i32,
    height: i32,
    header: bool,
    edge: i32,
) -> bool {
    let gap = if *blocks > 0 { edge } else { 0 };
    let cost = height + if header { GROUP_HEADER_HEIGHT } else { 0 } + gap;
    if cost > *budget {
        return false;
    }
    *budget -= cost;
    *blocks += 1;
    true
}

/// 一叠字幕块的总高度（行高之和 + 组标题 + 块间距 + 可能的分隔线）。
fn dialogue_stack_height(blocks: &[DialogueBlock], edge: i32) -> i32 {
    if blocks.is_empty() {
        return 0;
    }
    let rows: i32 = blocks
        .iter()
        .map(|(rows, _, _, header, _)| rows.height() + if header.is_some() { GROUP_HEADER_HEIGHT } else { 0 })
        .sum();
    let gaps = edge * (blocks.len() as i32 - 1);
    rows + gaps + if blocks_have_divider(blocks) { DIVIDER_HEIGHT } else { 0 }
}

fn caption_text(caption: &Caption, display: Display) -> (Vec<u16>, Vec<u16>) {
    // 与上游 GameSubCaption.qml:117-118 相同的 primary / secondary 选择。
    let selection = caption_layout::select(display, &caption.cue.source, &caption.cue.translation);
    (encode(&selection.primary), encode(&selection.secondary))
}

/// 两个面板矩形（相对视口坐标 `[x, y, w, h]`）是否相交。
fn panels_overlap(left: [i32; 4], right: [i32; 4]) -> bool {
    left[0] < right[0] + right[2]
        && right[0] < left[0] + left[2]
        && left[1] < right[1] + right[3]
        && right[1] < left[1] + left[3]
}

fn draw_caption(
    surface: &mut Surface,
    style: HudPanel,
    caption: &Caption,
    display: Display,
    kind: Module,
) {
    let height = surface.size()[1];
    let edge = caption_edge(style.font_size);
    let position = |content_height: i32| {
        let top = style
            .top_inset
            .unwrap_or_else(|| (height - content_height - edge).max(edge))
            .max(3);
        (top, (top + content_height).min(height))
    };
    if kind == Module::PoliceRadio {
        // 与游戏一致：警频预览按「最新一条」的块式排版（竖线 + 标签独占一行）。
        let row = BroadcastRow::measure_block(surface, caption, display, style);
        let (top, bottom) = position(row.height());
        row.draw(surface, top, bottom, style, true);
    } else {
        let rows = DialogueRows::measure(surface, caption, display, kind, style, None);
        let (top, bottom) = position(rows.height());
        rows.draw(surface, top, bottom, style, 255);
    }
}

/// 从上到下画一叠字幕块：历史旧句用较低的不透明度，当前句保持原亮度。
/// 其他对话组当前说话行不压暗，上一句压暗；当前组上一句同样按是否还在说区分。
fn other_conversation_label(locale: caption_layout::LabelLocale) -> &'static str {
    use caption_layout::LabelLocale::{En, Ko, Ru, ZhHans, ZhHant};
    match locale {
        ZhHans => "另一场对话",
        ZhHant => "另一場對話",
        Ko => "다른 대화",
        Ru => "Другой разговор",
        En => "Other conversation",
    }
}

/// 主对话上方的小字标题（高度放不下时的隐藏人数提示）。
fn current_conversation_label(locale: caption_layout::LabelLocale) -> &'static str {
    use caption_layout::LabelLocale::{En, Ko, Ru, ZhHans, ZhHant};
    match locale {
        ZhHans => "当前对话",
        ZhHant => "當前對話",
        Ko => "현재 대화",
        Ru => "Текущий разговор",
        En => "This conversation",
    }
}

fn hidden_speakers_label(count: u8, locale: caption_layout::LabelLocale) -> String {
    use caption_layout::LabelLocale::{En, Ko, Ru, ZhHans, ZhHant};
    match locale {
        ZhHans | ZhHant => format!("+{count} 人"),
        Ko => format!("+{count}명"),
        Ru => format!("+{count} чел."),
        En => format!("+{count} more"),
    }
}

/// 每个其他对话组 / 主对话上方的小字标题；被高度隐藏的活跃说话人显示为 `+N 人`。
fn draw_group_header(
    surface: &mut Surface,
    style: HudPanel,
    top: i32,
    bottom: i32,
    header: DialogueHeader,
) {
    if bottom <= top {
        return;
    }
    let (label, hidden) = match header {
        DialogueHeader::Other(hidden) => (other_conversation_label(style.label_locale), hidden),
        DialogueHeader::Main(hidden) => (current_conversation_label(style.label_locale), hidden),
        DialogueHeader::None => return,
    };
    let width = surface.size()[0];
    let edge = panel_edge(&style);
    let size = (style.font_size * 11 / 20).clamp(10, 16);
    let label = encode(label);
    let label_width = surface.text_width(&label, size, false);
    let text_right = (edge + label_width + 2).min((width - edge).max(edge));
    surface.text(
        &label,
        [edge, top, text_right, bottom],
        size,
        false,
        LEFT | SINGLE | MIDDLE,
        style.paint.body.bgra(WHITE, 150),
    );
    if hidden > 0 {
        let extra = encode(&hidden_speakers_label(hidden, style.label_locale));
        let extra_left = (edge + label_width + 4).min((width - edge).max(edge));
        let extra_right = (extra_left + surface.text_width(&extra, size, false) + 2)
            .min((width - edge).max(edge));
        if extra_right > extra_left {
            surface.text(
                &extra,
                [extra_left, top, extra_right, bottom],
                size,
                false,
                LEFT | SINGLE | MIDDLE,
                style.paint.prefix.bgra(WHITE, 205),
            );
        }
    }
}

/// 其他对话组和主对话之间的分隔线（一条细线）。
fn draw_conversation_divider(surface: &mut Surface, style: HudPanel, top: i32, bottom: i32) {
    if bottom <= top {
        return;
    }
    let width = surface.size()[0];
    let edge = panel_edge(&style);
    let mid = (top + bottom) / 2;
    if edge < width - edge {
        surface.fill_rect([edge, mid, width - edge, mid + 1], [150, 158, 168], 46);
    }
}

/// 对话栈位置过渡时长。
const DIALOGUE_SLIDE_DURATION: Duration = Duration::from_millis(160);

struct DialoguePose<'a> {
    now: Instant,
    animate: bool,
    prev_top: &'a [(u64, i32)],
    slides: &'a mut Vec<(u64, Instant, i32, i32)>,
    new_top: &'a mut Vec<(u64, i32)>,
    prev_blocks: &'a [DialogueSeen],
    ghosts: &'a mut Vec<DialogueGhost>,
    new_blocks: &'a mut Vec<DialogueSeen>,
}

/// 上一帧画出的对话块：显示身份、内容、实际行顶部与最终不透明度。
type DialogueSeen = (u64, DialogueRows, i32, u8);

/// 消失中的旧对话块，在原来位置淡出。
#[derive(Clone)]
struct DialogueGhost {
    key: u64,
    rows: DialogueRows,
    top: i32,
    started: Instant,
    from_alpha: u8,
}

/// 因高度裁掉/被新行顶掉而消失的块淡出时长。
const DIALOGUE_GHOST_DURATION: Duration = Duration::from_millis(160);

fn blend_slide((_, started, from, to): (u64, Instant, i32, i32), now: Instant) -> i32 {
    let elapsed = now.saturating_duration_since(started);
    if elapsed >= DIALOGUE_SLIDE_DURATION {
        return to;
    }
    let progress =
        ui_motion::ease_out_cubic(elapsed.as_secs_f32() / DIALOGUE_SLIDE_DURATION.as_secs_f32());
    (f64::from(from) + (f64::from(to) - f64::from(from)) * f64::from(progress)).round() as i32
}

fn dialogue_block_tops(blocks: &[DialogueBlock], edge: i32, start: i32) -> Vec<i32> {
    let mut tops = Vec::with_capacity(blocks.len());
    let mut cursor = start;
    let mut saw_other = false;
    let mut divider_drawn = false;
    for (rows, tier, _, header, _) in blocks {
        if !divider_drawn && saw_other && !tier.is_other() {
            cursor += DIVIDER_HEIGHT;
            divider_drawn = true;
        }
        if tier.is_other() {
            saw_other = true;
        }
        tops.push(cursor);
        if header.is_some() {
            cursor += GROUP_HEADER_HEIGHT;
        }
        cursor += rows.height() + edge;
    }
    tops
}

fn draw_dialogue_stack(
    surface: &mut Surface,
    style: HudPanel,
    blocks: &[DialogueBlock],
    scale: u8,
    mut pose: Option<&mut DialoguePose<'_>>,
) {
    if blocks.is_empty() {
        return;
    }
    let edge = panel_edge(&style);
    let height = surface.size()[1];
    let content = dialogue_stack_height(blocks, edge);
    let start = style
        .top_inset
        .unwrap_or_else(|| (height - content - edge).max(edge))
        .max(panel_top_min(&style));
    let tops = dialogue_block_tops(blocks, edge, start);
    let offsets: Vec<i32> = if let Some(pose) = pose.as_deref_mut() {
        let mut offsets = Vec::with_capacity(blocks.len());
        let mut slides: Vec<(u64, Instant, i32, i32)> = Vec::new();
        for (block, target) in blocks.iter().zip(tops.iter().copied()) {
            let key = block.4;
            if key == 0 {
                offsets.push(0);
                continue;
            }
            let prev = pose
                .prev_top
                .iter()
                .find(|(known, _)| *known == key)
                .map(|(_, value)| *value);
            let existing = pose
                .slides
                .iter()
                .find(|(known, ..)| *known == key)
                .copied()
                .filter(|record| {
                    pose.now.saturating_duration_since(record.1) < DIALOGUE_SLIDE_DURATION
                });
            let mut offset = 0;
            if pose.animate {
                if let Some(previous) = prev {
                    if previous == target {
                        if let Some(record) = existing {
                            slides.push(record);
                            offset = blend_slide(record, pose.now) - target;
                        }
                    } else {
                        let from = existing.map_or(previous, |record| blend_slide(record, pose.now));
                        let record = (key, pose.now, from, target);
                        slides.push(record);
                        offset = blend_slide(record, pose.now) - target;
                    }
                } else if block.1 == DialogueTier::Current {
                    // 新主句从下方（字幕带底边外）滑进来：位移量取自身高度 + 行距，
                    // 和旧主句上滑同一个量，两行保持固定行距整体上移，不会叠字。
                    let header = if block.3.is_some() { GROUP_HEADER_HEIGHT } else { 0 };
                    let from = target + header + block.0.height() + edge;
                    let record = (key, pose.now, from, target);
                    slides.push(record);
                    offset = blend_slide(record, pose.now) - target;
                }
            }
            pose.new_top.push((key, target));
            offsets.push(offset);
        }
        *pose.slides = slides;
        offsets
    } else {
        vec![0; blocks.len()]
    };
    // 上一帧有、这一帧没有的对话块（例如高度不够被裁掉）在旧位置淡出。
    if let Some(pose) = pose.as_deref_mut() {
        if pose.animate {
            let current_keys: Vec<u64> = blocks
                .iter()
                .map(|block| block.4)
                .filter(|key| *key != 0)
                .collect();
            pose.ghosts.retain(|ghost| !current_keys.contains(&ghost.key));
            // 现在这摞会扫过的位置（目标位置 + 正在滑动的剩余位移）。如果某条消失的
            // 旧行位置马上会被别人接手或滑过（旧主句滑进旧句槽），就不淡出它，
            // 避免两行字叠在一起看不清。
            let taken: Vec<(i32, i32)> = blocks
                .iter()
                .zip(tops.iter().copied().zip(offsets.iter().copied()))
                .map(|((rows, _, _, header, _), (top, offset))| {
                    let top = top + if header.is_some() { GROUP_HEADER_HEIGHT } else { 0 };
                    let bottom = top + rows.height() + offset.max(0);
                    (top, bottom)
                })
                .collect();
            for (key, rows, top, alpha) in pose.prev_blocks {
                if *key != 0
                    && !current_keys.contains(key)
                    && !pose.ghosts.iter().any(|ghost| ghost.key == *key)
                {
                    let ghost_top = *top;
                    let ghost_bottom = ghost_top + rows.height();
                    let overlaps = taken
                        .iter()
                        .any(|(other_top, other_bottom)| ghost_top < *other_bottom && *other_top < ghost_bottom);
                    if !overlaps {
                        pose.ghosts.push(DialogueGhost {
                            key: *key,
                            rows: rows.clone(),
                            top: ghost_top,
                            started: pose.now,
                            from_alpha: *alpha,
                        });
                    }
                }
            }
            pose.ghosts.retain(|ghost| {
                pose.now.saturating_duration_since(ghost.started) < DIALOGUE_GHOST_DURATION
            });
            for ghost in pose.ghosts.iter() {
                let elapsed = pose.now.saturating_duration_since(ghost.started);
                let level = ui_motion::fade_out(elapsed.as_secs_f32()
                    / DIALOGUE_GHOST_DURATION.as_secs_f32());
                let fade = u32::from(ui_motion::alpha(level));
                let alpha = ((u32::from(ghost.from_alpha) * fade) / 255) as u8;
                let top = ghost.top.max(0).min(height);
                let bottom = (top + ghost.rows.height()).min(height);
                if bottom > top {
                    ghost.rows.draw(surface, top, bottom, style, alpha);
                }
            }
        } else {
            pose.ghosts.clear();
        }
    }

    let mut new_blocks: Vec<DialogueSeen> = Vec::with_capacity(blocks.len());
    let mut cursor = start;
    let mut saw_other = false;
    let mut divider_drawn = false;
    for (index, (rows, tier, fade, header, key)) in blocks.iter().enumerate() {
        // 从「其他对话组」切到主对话之前画分隔线。
        if !divider_drawn && saw_other && !tier.is_other() {
            let top = cursor.min(height);
            let bottom = (cursor + DIVIDER_HEIGHT).min(height);
            draw_conversation_divider(surface, style, top, bottom);
            divider_drawn = true;
        }
        if tier.is_other() {
            saw_other = true;
        }
        let offset = offsets[index];
        let block_top = (tops[index] + offset).max(0);
        if header.is_some() && block_top < height {
            let top = block_top.min(height);
            let bottom = (top + GROUP_HEADER_HEIGHT).min(height);
            draw_group_header(surface, style, top, bottom, *header);
        }
        let row_top = if header.is_some() {
            block_top + GROUP_HEADER_HEIGHT
        } else {
            block_top
        };
        let next = row_top + rows.height();
        let bottom = next.min(height);
        let alpha = ((*fade as u32 * scale as u32) / 255) as u8;
        if row_top < bottom {
            rows.draw(surface, row_top, bottom, style, alpha);
        }
        if *key != 0 {
            new_blocks.push((*key, rows.clone(), row_top, alpha));
        }
        cursor = tops[index] + if header.is_some() { GROUP_HEADER_HEIGHT } else { 0 } + rows.height() + edge;
    }
    if let Some(pose) = pose.as_deref_mut() {
        *pose.new_blocks = new_blocks;
    }
}

/// 新句淡入与整句消失淡出的时长（系统关闭动画/设置关闭动效时不用）。
const DIALOGUE_FADE_IN: Duration = Duration::from_millis(120);
const DIALOGUE_FADE_OUT: Duration = Duration::from_millis(120);

/// 字幕文字的阴影档位。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptionShadow {
    /// 16 层柔光 + 描边（上游电台/播客）。
    Full,
    /// 16 层柔光但整体压到八成：路人白字在亮背景上要靠它才看得清，
    /// 亮度又不能像电台那样抢眼。
    Light,
}

#[derive(Clone)]
struct DialogueRows {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    accent: [u8; 3],
    prefix_size: i32,
    font_size: i32,
    original_size: i32,
    first: Option<InlineLine>,
    body_height: i32,
    /// 主文本实际折出的行数（由 `clamp_to_lines` 的结果给出，包含截断后的行数）。
    body_lines: i32,
    original_height: i32,
    /// 主行与副行之间的间隔（上游 `Column.spacing`：npc 3px，其余 2px）。
    original_gap: i32,
    /// 这一行的阴影档位。路人用轻一档的柔光（白字在亮背景上要看得清），
    /// 其它区域沿用上游的 16 层柔光。
    shadow: CaptionShadow,
}

impl DialogueRows {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        kind: Module,
        style: HudPanel,
        number: Option<u8>,
    ) -> Self {
        let selection =
            caption_layout::select(display, &caption.cue.source, &caption.cue.translation);
        let primary = encode(&selection.primary);
        let original = encode(&selection.secondary);
        let accent = kind.default_inks()[0];
        // 上游 NPC 没有柔光阴影，只有描边；路人白字落在亮背景上会糊成一片，
        // 所以这里给路人一档压低的柔光：可读性优先，观感仍接近上游。
        let shadow = if kind == Module::Npc {
            CaptionShadow::Light
        } else {
            CaptionShadow::Full
        };
        let preferred = style.font_size;
        let edge = panel_edge(&style);
        let width = (surface.size()[0] - 2 * edge).max(1);
        let empty = Self {
            primary: Vec::new(),
            original: Vec::new(),
            label: Vec::new(),
            accent,
            prefix_size: style.prefix_size,
            font_size: preferred,
            original_size: panel_original_size(&style, preferred),
            first: None,
            body_height: 0,
            body_lines: 0,
            original_height: 0,
            original_gap: 0,
            shadow,
        };
        // 上游 captionVisible：primary.trim() 为空时整条不显示（包括标签）。
        if !selection.visible() {
            return empty;
        }
        // 上游 `showSecondary` 与 `primaryLines` 都由字幕带高度（`band.height`）决定；
        // 我们用配置给这一块的字幕带高度 `style.bounds[3]`。位置预览把整块等比缩到
        // 缩略图里时，带高/字号按缩放前（游戏内）的值判定，保证和游戏同一框高一致。
        let band_height = style.bounds[3].max(1);
        let (design_band, design_font) = if style.preview_scale_permille == 1000 {
            (band_height, preferred)
        } else {
            (
                if style.design_band_height > 0 {
                    style.design_band_height
                } else {
                    band_height
                },
                if style.design_font_size > 0 {
                    style.design_font_size
                } else {
                    preferred
                },
            )
        };
        // 副行（原文）也留在字幕带里：带是上游给字幕的固定区域，超出部分由
        // `clip` 裁掉；我们这里直接不画，让整条字幕始终待在带内。
        let available = (band_height - edge - panel_top_inset(&style)).max(1);
        let label = if style.paint.prefix.opacity == 0 {
            Vec::new()
        } else {
            encode(&caption_layout::dialogue_prefix(
                kind == Module::Npc,
                caption.podcast,
                &caption.cue.speaker,
                caption.predicted,
                style.label_locale,
                number,
            ))
        };
        // 上游 `lineRatio = FontMetrics.height / 100`：用当前字体 100px 单行行高量出。
        let line_ratio = caption_line_ratio(surface);
        if !caption_layout::band_fits_one_line(design_band, line_ratio) {
            return empty;
        }
        let has_secondary = !original.is_empty();
        let show_secondary = caption_layout::show_secondary(design_band, has_secondary, line_ratio);
        let upstream_lines = caption_layout::primary_lines(design_band, show_secondary, line_ratio);
        // 上游始终按字幕带适配字号；我们的自动缩字是 `fit_text` 开关，开启时走同一公式。
        // 关闭（默认）时保持用户设定字号不动，放不下靠折行与下面的行数上限处理。
        let (font_size, design_font_size) = if style.fit_text {
            let fitted = caption_layout::fitted_font_size(
                design_font,
                design_band,
                show_secondary,
                upstream_lines,
                line_ratio,
            );
            let scaled = if style.preview_scale_permille == 1000 {
                fitted
            } else {
                preview_scaled_px(fitted, style.preview_scale_permille)
            };
            (scaled, fitted)
        } else {
            (preferred, design_font)
        };
        // 行数由「字幕带高度 + 实际字号」共同决定：上游给的是上限，字号跟着缩时
        // 上限就是放得下的行数；不缩字号（`fit_text` 关闭，默认）时还要按实际字号
        // 再算一次带里真放得下几行——只够一行却按两行排版，文字会溢出字幕带。
        let max_lines = caption_layout::max_primary_lines(
            design_band,
            show_secondary,
            line_ratio,
            design_font_size,
        );
        let prefix_size =
            (style.prefix_size * font_size / preferred.max(1)).clamp(1, (width / 5).max(1));
        let prefix_width = if label.is_empty() {
            0
        } else {
            surface.text_width(&label, prefix_size, false)
        };
        let first_width = if !label.is_empty() && !primary.is_empty() {
            (width - prefix_width).max(1)
        } else {
            width
        };
        // 上游主行：`Text.Wrap; maximumLineCount: primaryLines; elide: ElideRight`。
        let ellipsis = caption_layout::ellipsis_units();
        let ends = dialogue_line_ends(surface, &primary, width, first_width, font_size, false);
        // `lines_that_fit` 按上游 6 + 3 的常数估算可用高度，而实际排版可用高度按
        // `caption_edge` 上下各扣一点；临界带高下公式放行的多行会撑高面板、画到
        // 字幕带外。这里按实测 `body_height <= available` 收紧行数上限（不缩字号），
        // 超出部分仍由 `clamp_to_lines` 截断并补省略号。
        let mut line_cap = max_lines.max(1);
        let (primary, first, body_height, body_lines) = loop {
            let clamped = caption_layout::clamp_to_lines(
                &primary,
                &ends,
                line_cap as usize,
                |line| if line == 0 { first_width } else { width },
                |slice, limit| surface.text_width(slice, font_size, false) <= limit,
                &ellipsis,
            );
            let lines = clamped.lines as i32;
            let units = clamped.units;
            let first = (!label.is_empty() && !units.is_empty()).then(|| {
                let prefix_height = surface.measure(&label, width, prefix_size, false, SINGLE);
                InlineLine::measure(
                    surface,
                    &units,
                    width,
                    font_size,
                    false,
                    [prefix_width, prefix_height],
                    0,
                    0,
                )
            });
            let body = first.as_ref().map_or_else(
                || surface.measure(&units, width, font_size, false, LEFT | WRAP),
                InlineLine::height,
            );
            // 只剩一行时无处可减：字号不缩，单行仍放不下由区域本身兜底。
            if body <= available || line_cap <= 1 {
                break (units, first, body, lines);
            }
            line_cap -= 1;
        };
        let original_size = panel_original_size(&style, font_size);
        // 上游 originalLine：`maximumLineCount: 1; elide: ElideRight`，且只有
        // `showSecondary` 成立时才显示。
        let original_gap = if kind == Module::Npc { 3 } else { 2 };
        let original_gap = if style.preview_scale_permille == 1000 {
            original_gap
        } else {
            preview_scaled_px(original_gap, style.preview_scale_permille)
        };
        let (original, original_height) = if show_secondary {
            surface.with_original(|surface| {
                let ends = surface
                    .text_rows(&original, width, original_size, false, LEFT | WRAP)
                    .ends;
                let ends = if ends.is_empty() {
                    vec![original.len()]
                } else {
                    ends
                };
                let clamped = caption_layout::clamp_to_lines(
                    &original,
                    &ends,
                    1,
                    |_| width,
                    |slice, limit| surface.text_width(slice, original_size, false) <= limit,
                    &ellipsis,
                );
                let remaining = (available - body_height - original_gap).max(0);
                let line = surface.measure(&clamped.units, width, original_size, false, SINGLE);
                if remaining >= line {
                    (clamped.units, line)
                } else {
                    (Vec::new(), 0)
                }
            })
        } else {
            (Vec::new(), 0)
        };
        Self {
            primary,
            original,
            label,
            accent,
            prefix_size,
            font_size,
            original_size,
            first,
            body_height,
            body_lines,
            original_height,
            original_gap: if original_height > 0 { original_gap } else { 0 },
            shadow,
        }
    }

    fn height(&self) -> i32 {
        self.body_height + self.original_gap + self.original_height
    }

    /// 这一块实际画出来的文字行数（主文本折行 + 可见的原文副行）。
    fn visible_lines(&self) -> i32 {
        self.body_lines + i32::from(self.original_height > 0)
    }

    fn draw(
        &self,
        surface: &mut Surface,
        top: i32,
        bottom: i32,
        style: HudPanel,
        alpha: u8,
    ) {
        if self.body_height <= 0 && self.original_height <= 0 {
            return;
        }
        let font = self.font_size;
        let edge = panel_edge(&style);
        let left = edge;
        let right = surface.size()[0] - edge;
        let body_end = (top + self.body_height).min(bottom);
        let body = style.paint.body;
        // 整块统一乘一个不透明度：当前句 alpha=255 保持原值，历史旧句更低以区分新旧。
        let dim = |opacity: u8| ((u16::from(opacity) * u16::from(alpha) + 127) / 255) as u8;
        if let Some(first) = &self.first {
            let [prefix, line, _trail, rest] = first.left_bounds([left, top, right, body_end]);
            draw_dialogue_text(
                surface,
                self.shadow,
                &self.label,
                prefix,
                self.prefix_size,
                false,
                LEFT | SINGLE | MIDDLE,
                style.paint.prefix.bgra(self.accent, dim(255)),
            );
            draw_dialogue_text(
                surface,
                self.shadow,
                &self.primary[..first.first_end],
                line,
                font,
                false,
                LEFT | SINGLE | MIDDLE,
                body.bgra(WHITE, dim(255)),
            );
            draw_dialogue_text(
                surface,
                self.shadow,
                &self.primary[first.rest_start..],
                rest,
                font,
                false,
                LEFT | WRAP,
                body.bgra(WHITE, dim(255)),
            );
        } else {
            draw_dialogue_text(
                surface,
                self.shadow,
                &self.label,
                [left, top, right, body_end],
                self.prefix_size,
                false,
                LEFT | WRAP,
                style.paint.prefix.bgra(self.accent, dim(255)),
            );
            draw_dialogue_text(
                surface,
                self.shadow,
                &self.primary,
                [left, top, right, body_end],
                font,
                false,
                LEFT | WRAP,
                body.bgra(WHITE, dim(255)),
            );
        }
        if self.original_height > 0 {
            let original_top = body_end + self.original_gap;
            let original_color = body.bgra(ORIGINAL, dim(220));
            surface.with_original(|surface| {
                draw_dialogue_text(
                    surface,
                    self.shadow,
                    &self.original,
                    [
                        left,
                        original_top,
                        right,
                        bottom.min(original_top + self.original_height),
                    ],
                    self.original_size,
                    false,
                    LEFT | WRAP,
                    original_color,
                );
            });
        }
    }
}

/// 与 `InlineLine` 相同的首行缩进口径，量出主行每一行末尾的 UTF-16 下标。
///
/// 有内联前缀时首行可用宽度比后续行窄；否则两个宽度相同，直接一次分行。
fn dialogue_line_ends(
    surface: &mut Surface,
    text: &[u16],
    width: i32,
    first_width: i32,
    size: i32,
    bold: bool,
) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    if first_width == width {
        let rows = surface.text_rows(text, width.max(1), size, bold, LEFT | WRAP);
        return if rows.ends.is_empty() {
            vec![text.len()]
        } else {
            rows.ends
        };
    }
    let first = surface.text_rows(text, first_width.max(1), size, bold, LEFT | WRAP);
    let first_end = first
        .ends
        .first()
        .copied()
        .unwrap_or(text.len())
        .min(text.len());
    let mut ends = vec![first_end];
    let mut start = first_end;
    while start < text.len() && matches!(text[start], 10 | 13) {
        start += 1;
    }
    while start < text.len() && ends.len() < 64 {
        let rows = surface.text_rows(&text[start..], width.max(1), size, bold, LEFT | WRAP);
        let Some(&step) = rows.ends.first() else {
            break;
        };
        if step == 0 {
            break;
        }
        start = start.saturating_add(step).min(text.len());
        ends.push(start);
        if rows.count <= 1 {
            break;
        }
        while start < text.len() && matches!(text[start], 10 | 13) {
            start += 1;
        }
    }
    ends
}

/// 经典字幕正文：非 NPC 先画 16 层柔光阴影再画描边文字；NPC 只有描边（上游
/// `shadowTaps` 对 npc 返回空数组）。`color[3]` 为整体不透明度，阴影随之缩放。
#[allow(clippy::too_many_arguments)]
fn draw_dialogue_text(
    surface: &mut Surface,
    shadow: CaptionShadow,
    text: &[u16],
    bounds: [i32; 4],
    size: i32,
    bold: bool,
    flags: u32,
    color: [u8; 4],
) {
    if text.is_empty() || color[3] == 0 {
        return;
    }
    match shadow {
        CaptionShadow::Full | CaptionShadow::Light => {
            let base = caption_layout::shadow_taps_pixels();
            // 轻一档：同样的 16 层采样，整体不透明度压到八成。
            let scale = if shadow == CaptionShadow::Light { 205 } else { 255 };
            let taps: Vec<(i32, i32, u8)> = base
                .iter()
                .map(|&(dx, dy, opacity)| {
                    let scaled = (u32::from(opacity) * scale + 127) / 255;
                    (
                        dx,
                        dy,
                        ((scaled * u32::from(color[3]) + 127) / 255) as u8,
                    )
                })
                .collect();
            surface.shadowed_outline_text(
                text,
                bounds,
                size,
                bold,
                flags,
                color,
                &taps,
                caption_layout::SHADOW_INK,
            );
        }
    }
}

fn removed_broadcast(previous: &[FeedEntry], next: &[FeedEntry]) -> Option<usize> {
    let index = previous.iter().position(|old| !next.contains(old))?;
    (index < next.len()).then_some(index)
}

/// 多条模式需要的总高度：各行量体之和加间隔与上下留白。
fn broadcast_stack_height(
    surface: &mut Surface,
    style: HudPanel,
    rows: &[&Caption],
    display: Display,
) -> i32 {
    if rows.is_empty() {
        return 0;
    }
    let gap = (style.font_size / 3).max(4);
    let top = style.top_inset.unwrap_or(gap).max(3);
    let lines: i32 = rows
        .iter()
        .enumerate()
        .map(|(index, caption)| {
            // 最新一条按块式（标签独占一行）量，否则多行时窗口会少算一行，
            // 最旧的那条可能被裁掉。
            if index == 0 {
                let block = BroadcastRow::measure_block(surface, caption, display, style);
                if block.height() > 0 {
                    return block.height();
                }
            }
            BroadcastRow::measure(surface, caption, display, style).height()
        })
        .sum();
    lines + gap * (rows.len() as i32 - 1).max(0) + top + gap
}

fn broadcast_panel_height(
    surface: &mut Surface,
    style: HudPanel,
    rows: &[FeedEntry],
    display: Display,
) -> i32 {
    let captions: Vec<&Caption> = rows.iter().map(|entry| &entry.broadcast.caption).collect();
    style.bounds[3].max(broadcast_stack_height(surface, style, &captions, display))
}

#[allow(clippy::too_many_arguments)]
fn draw_broadcast_rows(
    surface: &mut Surface,
    style: HudPanel,
    rows: &[FeedEntry],
    pages: &[usize],
    now: Instant,
    display: Display,
    leave: Option<(usize, i32)>,
    newest: RadioFrame,
    demoted: Option<RadioFrame>,
    previous_heights: &[i32],
    enter: Option<f64>,
) -> (bool, Vec<i32>, Vec<(String, usize)>, i32) {
    let lines = rows.iter().zip(pages.iter().copied()).map(|(entry, page)| {
        let age = now.saturating_duration_since(entry.arrived_at).as_secs();
        (
            &entry.broadcast.caption,
            page,
            age.min(u32::MAX as u64) as u32,
        )
    });
    draw_broadcasts(
        surface,
        style,
        lines,
        display,
        leave,
        newest,
        demoted,
        previous_heights,
        enter,
    )
}

fn same_radio_identity(left: &Caption, right: &Caption) -> bool {
    police_label(&left.cue.speaker) == police_label(&right.cue.speaker)
}

#[allow(clippy::too_many_arguments)]
fn draw_broadcasts<'a>(
    surface: &mut Surface,
    style: HudPanel,
    broadcasts: impl IntoIterator<Item = (&'a Caption, usize, u32)>,
    display: Display,
    leave: Option<(usize, i32)>,
    newest: RadioFrame,
    demoted: Option<RadioFrame>,
    previous_heights: &[i32],
    enter: Option<f64>,
) -> (bool, Vec<i32>, Vec<(String, usize)>, i32) {
    let height = surface.size()[1];
    let gap = if style.preview_scale_permille == 1000 {
        (style.font_size / 3).max(4).min((height / 8).max(1))
    } else {
        preview_scaled_px(
            (style.design_font_size.max(1) / 3).max(4),
            style.preview_scale_permille,
        )
        .min((height / 8).max(1))
    };
    let top_edge = if style.preview_scale_permille == 1000 {
        style.top_inset.unwrap_or(gap).max(3).min(height / 4)
    } else {
        style
            .top_inset
            .unwrap_or(gap)
            .max(panel_top_min(&style))
            .min(height / 4)
    };
    let bottom_edge = height - gap;
    let available = (bottom_edge - top_edge).max(0);
    let mut paginated = false;
    let mut part_counts = Vec::new();
    let mut first_line = true;
    let rows: Vec<_> = broadcasts
        .into_iter()
        .filter_map(|(caption, page, _age)| {
            let is_newest = std::mem::replace(&mut first_line, false);
            let block = if is_newest {
                let row = BroadcastRow::measure_block(surface, caption, display, style);
                (row.height() <= available && row.height() > 0).then(|| vec![row])
            } else {
                None
            };
            let mut parts =
                block.unwrap_or_else(|| BroadcastRow::fit(surface, caption, display, style, available));
            // Recorded by audio id so a later line cannot inherit the split.
            part_counts.push((caption.audio_id.clone(), parts.len().max(1)));
            if parts.is_empty() {
                return None;
            }
            paginated |= parts.len() > 1;
            let index = page % parts.len();
            // 最新一条满亮；旧行统一走灰色（亮度见 OLD_ROW_ALPHA）。
            Some((parts.swap_remove(index), is_newest))
        })
        .collect();
    let count = complete_rows(rows.iter().map(|(row, _)| row.height()), available, gap);
    let heights: Vec<i32> = rows.iter().map(|(row, _)| row.height()).collect();
    // A region shorter than one whole line would otherwise show nothing even
    // though a line is being spoken. Keep the newest one and clip it instead.
    let count = if count == 0 && !rows.is_empty() && available > 0 {
        1
    } else {
        count
    };
    let drawn_lines: i32 = rows.iter().take(count).map(|(row, _)| row.lines).sum();
    // 切句入场时：新条插在最前面，原来那一行会往上挪到旧行的位置。
    // 用上一帧各行的实际高度算出每行「原来在哪」，动画开始时先画在原位，
    // 再滑到新位置——不在切换那一帧跳一下。
    let (new_tops, old_tops) = match enter {
        Some(_) if !previous_heights.is_empty() => {
            let tops = |heights: &[i32]| -> Vec<i32> {
                let mut tops = Vec::with_capacity(heights.len());
                let mut bottom = bottom_edge;
                for height in heights {
                    let top = bottom - *height;
                    tops.push(top);
                    bottom = top - gap;
                }
                tops
            };
            (tops(&heights), tops(previous_heights))
        }
        _ => (Vec::new(), Vec::new()),
    };
    let enter_remain = enter.map_or(0.0, |eased| 1.0 - eased);
    // 最新一行贴底；旧行在它上方，随被移走行留下的空隙收拢。
    let mut bottom = bottom_edge;
    for (index, (row, is_newest)) in rows.iter().take(count).enumerate() {
        if leave.is_some_and(|(slot, _)| slot == index) {
            bottom -= leave.map(|(_, gap_left)| gap_left).unwrap_or(0);
        }
        let full = row.height();
        if full <= 0 {
            continue;
        }
        let top = bottom - full;
        let clip_top = top.max(top_edge);
        let clip_bottom = bottom.min(height);
        // 旧行从上一帧的位置滑到新位置（换行/换条时整体高度会变）。
        let slide_dy = match (old_tops.get(index.wrapping_sub(1)), new_tops.get(index)) {
            (Some(old), Some(new)) if index >= 1 => {
                ((*old - *new) as f64 * enter_remain).round() as i32
            }
            _ => 0,
        };
        // 最新一条满亮、带竖线；被顶下去的那条在退位动画里从满亮淡到旧行
        // 的灰度，其余旧行一律灰色固定亮度。
        // 被顶下去的那条：块式（缩进在竖线右侧）变回旧行（贴左），所以
        // 横向也要从缩进处滑回竖线左缘，和纵向一起构成斜左上的一次换位。
        let slide_dx = if index == 1 {
            ((3.max(style.font_size / 12) + BAR_GAP) as f64 * enter_remain).round() as i32
        } else {
            0
        };
        let (opacity, frame) = if index == 0 {
            (255u8, newest)
        } else if index == 1 {
            match demoted {
                Some(frame) => (
                    255u8,
                    RadioFrame {
                        label_dx: frame.label_dx + slide_dx,
                        label_dy: frame.label_dy + slide_dy,
                        body_dx: frame.body_dx + slide_dx,
                        body_dy: frame.body_dy + slide_dy,
                        ..frame
                    },
                ),
                None => (OLD_ROW_ALPHA, RadioFrame::full()),
            }
        } else {
            (
                OLD_ROW_ALPHA,
                RadioFrame {
                    label_dx: slide_dx,
                    label_dy: slide_dy,
                    body_dx: slide_dx,
                    body_dy: slide_dy,
                    ..RadioFrame::full()
                },
            )
        };
        surface.with_vertical_text_clip([clip_top, clip_bottom], |surface| {
            row.paint(surface, top, bottom, style, opacity, frame, *is_newest);
        });
        bottom = top - gap;
    }
    (paginated, heights, part_counts, drawn_lines)
}

struct BroadcastRow {
    primary: Vec<u16>,
    original: Vec<u16>,
    label: Vec<u16>,
    /// 说话人角色色（只在「按角色着色」打开时用于最新一条的标签/竖线）。
    role: [u8; 3],
    sizes: [i32; 3],
    edge: i32,
    first: Option<InlineLine>,
    label_height: i32,
    main_height: i32,
    original_height: i32,
    /// 这一行实际画出来的文字行数（标签、正文、原文各自折行后的总行数）。
    lines: i32,
}

impl BroadcastRow {
    fn measure(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
    ) -> Self {
        Self::measure_mode(surface, caption, display, style, false)
    }

    /// 最新一条的块式排版：说话人独占一行（不带冒号），正文在下一行；
    /// 旧行则保持单行内联 `说话人：正文`。
    fn measure_block(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
    ) -> Self {
        Self::measure_mode(surface, caption, display, style, true)
    }

    fn measure_mode(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
        block: bool,
    ) -> Self {
        let (primary, original) = caption_text(caption, display);
        let (speaker, role) = police_label_in(&caption.cue.speaker, style.label_locale);
        let label = if style.paint.prefix.opacity == 0 {
            Vec::new()
        } else if block {
            encode(&format!("{speaker}"))
        } else {
            let separator = if matches!(
                style.label_locale,
                caption_layout::LabelLocale::ZhHans | caption_layout::LabelLocale::ZhHant
            ) {
                "："
            } else {
                ": "
            };
            encode(&format!("{speaker}{separator}"))
        };
        let sizes = [style.font_size, style.prefix_size, style.secondary_size];
        let mut row = Self::parts(surface, [primary, original, label], sizes, !block, block);
        row.role = role;
        row
    }

    fn parts(
        surface: &mut Surface,
        [primary, original, label]: [Vec<u16>; 3],
        [font, prefix, secondary]: [i32; 3],
        allow_inline: bool,
        stacked: bool,
    ) -> Self {
        let edge = caption_edge(font).min((surface.size()[0] / 8).max(0));
        // 块式排版要在左侧让出竖线和间距；测量也按缩进后的宽度折行，
        // 否则画的时候比量的时候窄，最后一行会被裁掉。
        let indent = if stacked {
            3.max(font / 12) + BAR_GAP
        } else {
            0
        };
        let width = (surface.size()[0] - edge - (edge + indent)).max(1);
        let prefix = prefix.min((width / 5).max(1));
        let label_width = surface.text_width(&label, prefix, true);
        let first =
            (allow_inline && !label.is_empty() && !primary.is_empty() && label_width <= width / 2)
                .then(|| {
                    let lead_height = surface.measure(&label, width, prefix, true, SINGLE);
                    InlineLine::measure(
                        surface,
                        &primary,
                        width,
                        font,
                        false,
                        [label_width, lead_height],
                        0,
                        0,
                    )
                });
        let label_height = if first.is_none() {
            surface.measure(&label, width, prefix, true, LEFT | WRAP)
        } else {
            0
        };
        let main_height = first.as_ref().map_or_else(
            || surface.measure(&primary, width, font, false, LEFT | WRAP),
            InlineLine::height,
        );
        let original_height = surface.with_original(|surface| {
            surface.measure(&original, width, secondary, false, LEFT | WRAP)
        });
        let line_count =
            |surface: &mut Surface, text: &[u16], size: i32, bold: bool, flags: u32| {
                if text.is_empty() {
                    0
                } else {
                    surface
                        .text_rows(text, width, size, bold, flags)
                        .count
                        .max(1)
                }
            };
        let main_lines = if primary.is_empty() {
            0
        } else if let Some(line) = &first {
            let rest = &primary[line.rest_start.min(primary.len())..];
            1 + if rest.is_empty() {
                0
            } else {
                line_count(surface, rest, font, false, LEFT | WRAP)
            }
        } else {
            line_count(surface, &primary, font, false, LEFT | WRAP)
        };
        let label_lines = if label.is_empty() || label_height <= 0 {
            0
        } else {
            line_count(surface, &label, prefix, true, LEFT | WRAP)
        };
        let original_lines = if original.is_empty() || original_height <= 0 {
            0
        } else {
            line_count(surface, &original, secondary, false, LEFT | WRAP)
        };
        Self {
            primary,
            original,
            label,
            role: POLICE_LABEL_RGB,
            sizes: [font, prefix, secondary],
            edge,
            first,
            label_height,
            main_height,
            original_height,
            lines: label_lines + main_lines + original_lines,
        }
    }

    fn fit(
        surface: &mut Surface,
        caption: &Caption,
        display: Display,
        style: HudPanel,
        available: i32,
    ) -> Vec<Self> {
        let minimum = (style.font_size * 2 / 3).max(11).min(style.font_size);
        let scale = |size: i32, font: i32| (size * font / style.font_size).max(1);
        let mut current = Self::measure(surface, caption, display, style);
        if current.height() <= available {
            return vec![current];
        }
        let mut previous = style.font_size;
        let shrink = if style.fit_text {
            &[(style.font_size * 5 / 6).max(minimum), minimum][..]
        } else {
            &[][..]
        };
        for font in shrink.iter().copied() {
            if font == previous {
                continue;
            }
            previous = font;
            current = Self::parts(
                surface,
                [current.primary, current.original, current.label],
                [
                    font,
                    scale(style.prefix_size, font),
                    scale(style.secondary_size, font),
                ],
                true,
                false,
            );
            if current.height() <= available {
                return vec![current];
            }
        }

        // A single message can be taller than the entire configured region.
        // Page the wrapped translation and original, keeping their order.
        let mut label = current.label;
        let sizes = current.sizes.map(|size| size.min((available / 2).max(1)));
        let heading = Self::parts(
            surface,
            [Vec::new(), Vec::new(), label.clone()],
            sizes,
            false,
            false,
        );
        let label_height = if heading.label_height * 2 > available {
            label.clear();
            0
        } else {
            heading.label_height
        };
        let body_height = available - label_height;
        let width = (surface.size()[0] - 2 * heading.edge).max(1);
        let primary = String::from_utf16_lossy(&current.primary);
        let original = String::from_utf16_lossy(&current.original);
        let translate = |surface: &mut Surface, text: &str, font| {
            CardText::measure_rows(surface, text, None, width, [font, font], 0, body_height)
        };
        let mut rows = Vec::new();
        if !primary.is_empty() {
            rows.extend(
                translate(surface, &primary, sizes[0])
                    .into_iter()
                    .map(|part| {
                        Self::parts(
                            surface,
                            [part.text, Vec::new(), label.clone()],
                            sizes,
                            false,
                            false,
                        )
                    }),
            );
        }
        if !original.is_empty() {
            let parts = surface.with_original(|surface| translate(surface, &original, sizes[2]));
            rows.extend(parts.into_iter().map(|part| {
                Self::parts(
                    surface,
                    [Vec::new(), part.text, label.clone()],
                    sizes,
                    false,
                    false,
                )
            }));
        }
        rows
    }

    fn height(&self) -> i32 {
        self.label_height + self.main_height + self.original_height
    }

    fn draw(&self, surface: &mut Surface, top: i32, bottom: i32, style: HudPanel, latest: bool) {
        self.paint(
            surface,
            top,
            bottom,
            style,
            if latest { 255 } else { OLD_ROW_ALPHA },
            RadioFrame::full(),
            latest,
        );
    }

    fn paint(
        &self,
        surface: &mut Surface,
        top: i32,
        bottom: i32,
        style: HudPanel,
        opacity: u8,
        frame: RadioFrame,
        latest: bool,
    ) {
        let [font, prefix_size, original_size] = self.sizes;
        let edge = self.edge;
        let width = surface.size()[0];
        let right = width - edge;
        let scale = |value: u8, factor: u8| ((u32::from(value) * u32::from(factor)) / 255) as u8;
        let label_opacity = scale(opacity, frame.label_opacity);
        let body_opacity = scale(opacity, frame.body_opacity);
        // 说话人标签用设置里的「标题/标签」颜色（没设置就用警频默认色），
        // 正文用设置里的正文颜色；旧行整体走灰色，不再按角色各自染色。
        let prefix = if latest {
            if style.police_role_colors {
                style.paint.prefix.bgra_fixed(self.role, label_opacity)
            } else {
                style.paint.prefix.bgra(POLICE_LABEL_RGB, label_opacity)
            }
        } else {
            gray_ink(OLD_ROW_LABEL_RGB, label_opacity)
        };
        let body = style.paint.body;
        let ink = if latest {
            body.bgra(WHITE, body_opacity)
        } else {
            gray_ink(OLD_ROW_BODY_RGB, body_opacity)
        };
        let original_ink = if latest {
            body.bgra(ORIGINAL, body_opacity.min(215))
        } else {
            gray_ink(OLD_ROW_BODY_RGB, body_opacity)
        };
        // 最新一条走块式：左侧竖线顶部比标签文字略低一点，底部落到第二行（正文
        // 第一行）的中间；标签和正文都缩进到竖线右侧，留一道小缝。旧行保持
        // 单行内联、不带竖线。
        let bar = 3.max(style.font_size / 12);
        let label_left = if latest { edge + bar + BAR_GAP } else { edge };
        let body_top = (top + self.label_height).min(bottom);
        let split = (body_top + self.main_height).min(bottom);
        // 正文一行的行高（思源黑体约 1.448em），用来把竖线底部定在第一行正中。
        let body_line = ((font as f32) * 1.448).round() as i32;
        let bar_top = (top + (prefix_size * 2 / 10).max(1)).min(bottom);
        let bar_bottom = (body_top + body_line / 2).min(bottom).max(bar_top);
        // 切句动效只挪绘制矩形：标签上下浮、正文左右滑，排版宽度保持不变。
        let shift = |bounds: [i32; 4], dx: i32, dy: i32| -> [i32; 4] {
            let left = (bounds[0] + dx).clamp(0, width);
            let right = (bounds[2] + dx).clamp(left, width);
            [left, bounds[1] + dy, right, bounds[3] + dy]
        };
        // 动画会把文字挪出原来的矩形：裁剪框取「原位置 ∪ 挪动后位置」，
        // 免得滑到一半的字被裁掉。
        let union = |a: [i32; 4], b: [i32; 4]| -> [i32; 4] {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        };
        if latest && bar_bottom > bar_top {
            surface.fill([edge, bar_top, edge + bar, bar_bottom], prefix);
        }
        if let Some(first) = &self.first {
            let [label, line, _trail, rest] = first.left_bounds([label_left, top, right, split]);
            let label_rect = shift(label, frame.label_dx, frame.label_dy);
            let line_rect = shift(line, frame.body_dx, frame.body_dy);
            let rest_rect = shift(rest, frame.body_dx, frame.body_dy);
            // 切句动效会临时平移绘制矩形：裁在自己的列里，滑入的正文不会压到
            // 左边的说话人标签，上浮的标签也不会掉进正文行里。
            surface.with_text_clip_rect(union(label, label_rect), |surface| {
                surface.text(
                    &self.label,
                    label_rect,
                    prefix_size,
                    true,
                    LEFT | SINGLE | MIDDLE,
                    prefix,
                );
            });
            surface.with_text_clip_rect(union([line[0], line[1], right, line[3]], line_rect), |surface| {
                surface.text(
                    &self.primary[..first.first_end],
                    line_rect,
                    font,
                    false,
                    LEFT | SINGLE | MIDDLE,
                    ink,
                );
            });
            surface.with_text_clip_rect(union([rest[0], rest[1], right, rest[3]], rest_rect), |surface| {
                surface.text(
                    &self.primary[first.rest_start..],
                    rest_rect,
                    font,
                    false,
                    LEFT | WRAP,
                    ink,
                );
            });
        } else {
            let label_rect = shift([label_left, top, right, body_top], frame.label_dx, frame.label_dy);
            surface.with_text_clip_rect(
                union([label_left, top, right, body_top], label_rect),
                |surface| {
                    surface.text(
                        &self.label,
                        label_rect,
                        prefix_size,
                        true,
                        LEFT | WRAP,
                        prefix,
                    );
                },
            );
            let body_rect = shift([label_left, body_top, right, split], frame.body_dx, frame.body_dy);
            surface.with_text_clip_rect(union([label_left, body_top, right, split], body_rect), |surface| {
                surface.text(
                    &self.primary,
                    body_rect,
                    font,
                    false,
                    LEFT | WRAP,
                    ink,
                );
            });
        }
        surface.with_original(|surface| {
            let original_rect = shift([label_left, split, right, bottom], frame.body_dx, frame.body_dy);
            surface.with_text_clip_rect(
                union([label_left, split, right, bottom], original_rect),
                |surface| {
                    surface.text(
                        &self.original,
                        original_rect,
                        original_size,
                        false,
                        LEFT | WRAP,
                        original_ink,
                    );
                },
            );
        });
    }
}

fn police_label(speaker: &str) -> &str {
    use crate::police_status::{speaker_kind, SpeakerKind};
    match speaker_kind(speaker) {
        SpeakerKind::Dispatch => "调度中心",
        SpeakerKind::AirSupport => "空中支援",
        SpeakerKind::AirUnit => "空中单位",
        SpeakerKind::Ground => "地面警员",
        SpeakerKind::Military => "军方",
        SpeakerKind::Channel => "警用频道",
        SpeakerKind::Other => speaker.trim(),
    }
}

/// 警频标签按字幕语言显示（未知语言退回简体）。
fn police_label_in(speaker: &str, locale: caption_layout::LabelLocale) -> (String, [u8; 3]) {
    use crate::police_status::{speaker_kind, SpeakerKind};
    use caption_layout::LabelLocale::{En, Ko, Ru, ZhHans, ZhHant};
    // 角色色：只给「按角色着色」可选项用（调度中心/警用频道用默认标签色，
    // 其余角色各一色）。默认关闭时全部走设置里的「标题/标签」颜色。
    let (label, color) = match speaker_kind(speaker) {
        SpeakerKind::Dispatch => (
            match locale {
                ZhHans => "调度中心",
                ZhHant => "調度中心",
                Ko => "관제 센터",
                Ru => "Диспетчер",
                En => "Dispatch",
            },
            POLICE_LABEL_RGB,
        ),
        SpeakerKind::AirSupport => (
            match locale {
                ZhHans => "空中支援",
                ZhHant => "空中支援",
                Ko => "공중 지원",
                Ru => "Авиаподдержка",
                En => "Air support",
            },
            [222, 209, 140],
        ),
        SpeakerKind::AirUnit => (
            match locale {
                ZhHans => "空中单位",
                ZhHant => "空中單位",
                Ko => "공중 부대",
                Ru => "Авиаподразделение",
                En => "Air unit",
            },
            [196, 206, 150],
        ),
        SpeakerKind::Ground => (
            match locale {
                ZhHans => "地面警员",
                ZhHant => "地面警員",
                Ko => "지상 경찰",
                Ru => "Наземный офицер",
                En => "Ground officer",
            },
            [241, 188, 142],
        ),
        SpeakerKind::Military => (
            match locale {
                ZhHans => "军方",
                ZhHant => "軍方",
                Ko => "군",
                Ru => "Военные",
                En => "Military",
            },
            [155, 196, 175],
        ),
        SpeakerKind::Channel => (
            match locale {
                ZhHans => "警用频道",
                ZhHant => "警用頻道",
                Ko => "경찰 채널",
                Ru => "Полицейский канал",
                En => "Police channel",
            },
            POLICE_LABEL_RGB,
        ),
        SpeakerKind::Other => (speaker.trim(), POLICE_LABEL_RGB),
    };
    (label.to_owned(), color)
}

/// 方案 §07.3 的时间桶（刚刚 / N 秒前 / N分M秒前 / N 分钟前 / N 小时前）。
fn age_label(seconds: u32) -> String {
    crate::police_status::lifecycle::format_age(f64::from(seconds))
}

struct CardText {
    text: Vec<u16>,
    age: Vec<u16>,
    text_height: i32,
    height: i32,
    age_column: i32,
    /// 分段；空表示整行用单色画（`text` + `tone`）。
    runs: Vec<CardRun>,
    /// 整行的默认语气（`runs` 为空时使用）。
    tone: Tone,
    /// 整行只有一种颜色时的动画键（`runs` 为空时用；0 表示不参与动画）。
    motion: u64,
    /// 不折行的正文行放不下时超出的宽度（像素）；> 0 时这一行横向走马灯滚动，
    /// 不截断也不提前换行。普通（折行）行是 0。
    overflow: i32,
    /// 时间列放不下的宽度（像素，> 0 时时间文字也走马灯滚动；字号不缩）。
    age_overflow: i32,
}

/// 一行里的一段文字。颜色只由语义语气 `tone` 决定（方案 §08.2）。
///
/// `motion` 是这一段自己的动画键（事实身份 + 修订号）：一段文字变了就只让
/// 它自己淡入和高亮，同行其它段不受影响（方案 V4 §04.2 / E13）。
struct CardRun {
    text: Vec<u16>,
    tone: Tone,
    width: i32,
    motion: u64,
}

/// 语气 → 最终 BGRA。渲染端在画的这一层才做 RGB→BGRA（方案 §08.3）。
type ToneInk<'a> = &'a dyn Fn(Tone) -> [u8; 4];

/// 逐字符宽度。中英文都按字符累加即可，`Surface::text_width` 本身就是整段度量，
/// 单个字符量出来的和整段差在 1px 内，够用来做贪心折行。
fn run_widths(surface: &mut Surface, text: &str, font: i32, bold: bool) -> Vec<(char, i32)> {
    text.chars()
        .map(|ch| {
            let mut buffer = [0u16; 2];
            let width = surface.text_width(ch.encode_utf16(&mut buffer), font, bold);
            (ch, width)
        })
        .collect()
}

/// 行首禁则：这些标点不该出现在一行的开头（方案 §08.5）。
fn is_closing_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '、'
            | '；'
            | '：'
            | '？'
            | '！'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '…'
            | '·'
            | ','
            | '.'
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
            | '%'
    )
}

/// 把当前缓冲收成一段，追加到最近一行。
fn flush_run(
    rows: &mut Vec<Vec<CardRun>>,
    buffer: &[(char, i32)],
    tone: Tone,
    width: i32,
    motion: u64,
) {
    if buffer.is_empty() {
        return;
    }
    let text: String = buffer.iter().map(|(ch, _)| *ch).collect();
    if let Some(row) = rows.last_mut() {
        row.push(CardRun {
            text: encode(&text),
            tone,
            width,
            motion,
        });
    }
}

impl CardText {
    fn measure(
        surface: &mut Surface,
        text: &str,
        age: Option<u32>,
        width: i32,
        sizes: [i32; 2],
        bold: bool,
        age_column: i32,
    ) -> Self {
        let [font, age_size] = sizes;
        let text = encode(text);
        let age = age.map_or_else(Vec::new, |value| encode(&age_label(value)));
        let age_column = if age.is_empty() { 0 } else { age_column };
        let text_height =
            surface.measure(&text, (width - age_column).max(1), font, bold, LEFT | WRAP);
        let age_height = surface.measure(&age, width, age_size, false, LEFT | SINGLE);
        let height = if age_column == 0 {
            text_height + age_height
        } else {
            text_height.max(age_height)
        };
        Self {
            text,
            age,
            text_height,
            height,
            age_column,
            runs: Vec::new(),
            tone: Tone::Primary,
            motion: 0,
            overflow: 0,
            age_overflow: 0,
        }
    }

    /// 带颜色的行：按片段折行，**换行后每一段还是原来的颜色**（D11）。
    ///
    /// 返回值至少一行；时间列只挂在第一行，多行时右对齐显示（方案 §07.1 / D13）。
    fn measure_spans(
        surface: &mut Surface,
        spans: &[DisplaySpan],
        time: Option<&DisplayTime>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
        gap: i32,
    ) -> Vec<Self> {
        Self::measure_spans_weighted(surface, spans, time, width, sizes, age_column, false, gap)
    }

    /// 按实际字重测量折行：标题绘制用粗体，测量也必须用粗体，否则换行位置
    /// 与绘制宽度不一致会把最后一个字裁掉（T24）。
    fn measure_spans_weighted(
        surface: &mut Surface,
        spans: &[DisplaySpan],
        time: Option<&DisplayTime>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
        bold: bool,
        gap: i32,
    ) -> Vec<Self> {
        let [font, age_size] = sizes;
        let age = time.map_or_else(Vec::new, |value| encode(&value.bucket_text));
        let age_column = if age.is_empty() { 0 } else { age_column };
        let text_width = (width - age_column).max(1);
        let mut rows: Vec<Vec<CardRun>> = vec![Vec::new()];
        let mut used = 0;
        for span in spans {
            // 每个片段一个动画键：这一段变了才重播它自己的动画。
            let motion = fragment_key(span);
            let mut buffer: Vec<(char, i32)> = Vec::new();
            let mut buffer_width = 0;
            for (ch, ch_width) in run_widths(surface, &span.text, font, bold) {
                if used + buffer_width + ch_width > text_width && (buffer_width > 0 || used > 0) {
                    // 行首禁则：别把标点甩到下一行开头，把上一个字一起带下去。
                    let mut carry = None;
                    if is_closing_punctuation(ch) && buffer.len() > 1 {
                        if let Some(last) = buffer.pop() {
                            buffer_width -= last.1;
                            carry = Some(last);
                        }
                    }
                    flush_run(&mut rows, &buffer, span.tone, buffer_width, motion);
                    // 关键：flush 只把 buffer 复制成一段写进上一行，不清空的话
                    // 后续字符会叠加在整段旧文本后面，折行后把整行重复画一遍。
                    buffer.clear();
                    buffer_width = 0;
                    rows.push(Vec::new());
                    used = 0;
                    if let Some(last) = carry {
                        buffer.push(last);
                        buffer_width = last.1;
                    }
                }
                buffer.push((ch, ch_width));
                buffer_width += ch_width;
            }
            flush_run(&mut rows, &buffer, span.tone, buffer_width, motion);
            used += buffer_width;
        }
        // 折行正好落在段尾时会多出一个空行，去掉它，别在卡上留一条空行。
        while rows.len() > 1 && rows.last().is_some_and(|row| row.is_empty()) {
            rows.pop();
        }
        if rows.len() == 1 && rows[0].is_empty() {
            rows[0].push(CardRun {
                text: Vec::new(),
                tone: Tone::Primary,
                width: 0,
                motion: 0,
            });
        }
        let mut output = Vec::with_capacity(rows.len());
        for (index, runs) in rows.into_iter().enumerate() {
            let joined: String = runs
                .iter()
                .map(|run| String::from_utf16_lossy(&run.text))
                .collect();
            let text = encode(&joined);
            let text_height = surface.measure(&text, text_width, font, bold, LEFT | SINGLE);
            let row_age = if index == 0 { age.clone() } else { Vec::new() };
            let age_height = surface.measure(&row_age, width, age_size, false, LEFT | SINGLE);
            let row_column = if row_age.is_empty() { 0 } else { age_column };
            let height = if row_column == 0 {
                text_height + age_height
            } else {
                text_height.max(age_height)
            };
            let age_overflow = if row_age.is_empty() {
                0
            } else {
                (surface.text_width(&row_age, age_size, false) - (row_column - gap).max(1)).max(0)
            };
            let tone = runs.first().map_or(Tone::Primary, |run| run.tone);
            output.push(Self {
                text,
                age: row_age,
                text_height,
                height,
                age_column: row_column,
                runs,
                tone,
                motion: 0,
                // 折行行：每行都在可用宽度内，不需要走马灯。
                overflow: 0,
                age_overflow,
            });
        }
        output
    }

    /// 单行测量（不折行）：一条情报占一行，多片段保持各自颜色；放不下时把超出
    /// 的宽度记在 `overflow` 里，由绘制端按 `ticker_offset` 横向走马灯滚出来。
    ///
    /// 静态警情卡的文字不再折成多行（折行会让卡片变高、被整条折到后几页），
    /// 也不会截断：超出的部分滚动显示，全部文字都能看到。
    fn measure_spans_single(
        surface: &mut Surface,
        spans: &[DisplaySpan],
        time: Option<&DisplayTime>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
        gap: i32,
    ) -> Self {
        let [font, age_size] = sizes;
        let age = time.map_or_else(Vec::new, |value| encode(&value.bucket_text));
        let age_column = if age.is_empty() { 0 } else { age_column };
        let text_width = (width - age_column).max(1);
        let mut runs = Vec::new();
        let mut total = 0i32;
        for span in spans {
            let motion = fragment_key(span);
            let widths = run_widths(surface, &span.text, font, false);
            let run_width: i32 = widths.iter().map(|(_, width)| *width).sum();
            if span.text.is_empty() || run_width <= 0 {
                continue;
            }
            runs.push(CardRun {
                text: encode(&span.text),
                tone: span.tone,
                width: run_width,
                motion,
            });
            total += run_width;
        }
        if runs.is_empty() {
            runs.push(CardRun {
                text: Vec::new(),
                tone: Tone::Primary,
                width: 0,
                motion: 0,
            });
        }
        let joined: String = runs
            .iter()
            .map(|run| String::from_utf16_lossy(&run.text))
            .collect();
        let text = encode(&joined);
        let text_height = surface.measure(
            &text,
            text_width.max(total).max(1),
            font,
            false,
            LEFT | SINGLE,
        );
        let age_height = surface.measure(&age, width, age_size, false, LEFT | SINGLE);
        let height = if age_column == 0 {
            text_height + age_height
        } else {
            text_height.max(age_height)
        };
        let tone = runs.first().map_or(Tone::Primary, |run| run.tone);
        let age_overflow = if age.is_empty() {
            0
        } else {
            (surface.text_width(&age, age_size, false) - (age_column - gap).max(1)).max(0)
        };
        Self {
            text,
            age,
            text_height,
            height,
            age_column,
            runs,
            tone,
            motion: 0,
            overflow: (total - text_width).max(0),
            age_overflow,
        }
    }

    fn measure_rows(
        surface: &mut Surface,
        text: &str,
        mut age: Option<u32>,
        width: i32,
        sizes: [i32; 2],
        age_column: i32,
        page_height: i32,
    ) -> Vec<Self> {
        let mut remaining = text;
        let mut rows = Vec::new();
        loop {
            let value = Self::measure(surface, remaining, age, width, sizes, false, age_column);
            if value.height <= page_height || remaining.is_empty() {
                rows.push(value);
                break;
            }
            let ends: Vec<_> = remaining
                .char_indices()
                .skip(1)
                .map(|(index, _)| index)
                .chain(std::iter::once(remaining.len()))
                .collect();
            let count = ends.partition_point(|&end| {
                Self::measure(
                    surface,
                    &remaining[..end],
                    age,
                    width,
                    sizes,
                    false,
                    age_column,
                )
                .height
                    <= page_height
            });
            if count == 0 {
                // Keep the timestamp on a separate row when the page only fits one line.
                if age.is_some() {
                    let time = Self::measure(surface, "", age, width, sizes, false, 0);
                    if time.height <= page_height {
                        rows.push(time);
                        age = None;
                        continue;
                    }
                }
                rows.push(value);
                break;
            }
            let end = ends[count - 1];
            let end = if remaining[..end].ends_with(|ch: char| ch.is_ascii_alphanumeric())
                && remaining[end..].starts_with(|ch: char| ch.is_ascii_alphanumeric())
            {
                remaining[..end]
                    .rfind(char::is_whitespace)
                    .filter(|split| *split >= end / 2)
                    .unwrap_or(end)
            } else {
                end
            };
            rows.push(Self::measure(
                surface,
                &remaining[..end],
                age,
                width,
                sizes,
                false,
                age_column,
            ));
            remaining = remaining[end..].trim_start();
            if remaining.is_empty() {
                break;
            }
            age = None;
        }
        rows
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        surface: &mut Surface,
        [left, top, right, bottom]: [i32; 4],
        [font, age_size]: [i32; 2],
        bold: bool,
        ink: ToneInk,
        gap: i32,
        motion: &std::collections::HashMap<u64, Duration>,
        scroll_x: i32,
    ) {
        let text_right = right - self.age_column;
        let text_bottom = bottom.min(top + self.text_height);
        if self.runs.is_empty() {
            surface.text(
                &self.text,
                [left, top, text_right, text_bottom],
                font,
                bold,
                LEFT | WRAP | NO_TRIM,
                fragment_ink(ink(self.tone), motion.get(&self.motion).copied()),
            );
        } else {
            // 分段逐段画：每段的宽度在度量时已经算好，这里只累加横坐标。
            // 超宽的单行按 `scroll_x` 向左平移（走马灯），裁在自己的文字列里：
            // 不盖时间列/段名列，也不截断字形——整行滚一遍都能看到。
            let clip = [left, top, text_right, bottom];
            surface.with_text_clip_rect(clip, |surface| {
                let mut x = left - scroll_x;
                for run in &self.runs {
                    if run.text.is_empty() {
                        continue;
                    }
                    surface.text(
                        &run.text,
                        [x, top, x + run.width + 2, text_bottom],
                        font,
                        bold,
                        LEFT | SINGLE | NO_TRIM,
                        // §04.2 / E13：动画按片段算，同一行里只有变了的那一段在闪。
                        fragment_ink(ink(run.tone), motion.get(&run.motion).copied()),
                    );
                    x += run.width;
                }
            });
        }
        let age_bounds = if self.age_column == 0 {
            [left, text_bottom, right, bottom]
        } else {
            [text_right + gap, top, right, bottom]
        };
        // 方案 V2 §7.1 / D13：时间列右对齐，多行时只第一行带时间。
        if !self.age.is_empty() {
            if self.age_overflow > 0 {
                // 时间列放不下（字号不缩）：横向走马灯滚动，裁在自己的列里，
                // 不盖正文，也不把尾巴换成「…」。
                let age = self
                    .runs
                    .iter()
                    .find(|run| run.motion != 0)
                    .and_then(|run| motion.get(&run.motion).copied())
                    .unwrap_or(Duration::ZERO);
                let scroll = ticker_offset(self.age_overflow, age);
                let age_width = (age_bounds[2] - age_bounds[0]) + self.age_overflow;
                surface.with_text_clip_rect(age_bounds, |surface| {
                    surface.text(
                        &self.age,
                        [
                            age_bounds[0] - scroll,
                            age_bounds[1],
                            age_bounds[0] - scroll + age_width + 2,
                            age_bounds[3],
                        ],
                        age_size,
                        false,
                        LEFT | SINGLE | NO_TRIM,
                        ink(Tone::Time),
                    );
                });
            } else {
                surface.text(
                    &self.age,
                    age_bounds,
                    age_size,
                    false,
                    RIGHT | SINGLE | NO_TRIM,
                    ink(Tone::Time),
                );
            }
        }
    }
}

struct SurfaceMetrics<'a> {
    surface: std::cell::RefCell<&'a mut Surface>,
    /// 上游警频：每段文字按 `captionFont` 规则整段选字体，不把混排里的
    /// 拉丁片段单独切到 Roboto Condensed。状态卡整张卡统一用 uiFont。
    caption_fonts: bool,
    /// 设置页的外观覆盖（字号、颜色、不透明度）。默认值即上游原始外观。
    look: upstream::UpstreamLook,
    /// 布局测量用的设计像素字间距（上游引擎在设计坐标系里排版）。
    letter_spacing: i32,
}

impl Metrics for SurfaceMetrics<'_> {
    fn look(&self) -> Option<&upstream::UpstreamLook> {
        Some(&self.look)
    }

    fn advance(&self, text: &str, size: f32, weight: Weight) -> f32 {
        let size = size.round().max(1.0) as i32;
        let bold = matches!(weight, Weight::Medium | Weight::DemiBold);
        let mut surface = self.surface.borrow_mut();
        if self.caption_fonts {
            surface.set_latin_split(!upstream::has_cjk(text));
        }
        // 上游引擎按 1080p 设计坐标排版，字间距也必须按设计像素量宽；
        // 调用方在推进前已把 Surface 字间距设为设计值，画之前再换回物理像素。
        let _ = self.letter_spacing;
        surface.text_width_str(text, size, bold) as f32
    }

    fn line_height(&self, size: f32, _weight: Weight) -> f32 {
        // 思源黑体 hhea/win 行高 = 1.16em + 0.288em = 1.448em，对应上游 Qt FontMetrics；
        // 上游用 Math.ceil(metrics.height) 取整，这里返回未取整值，由调用方 ceil。
        (size * 1.448).max(1.0)
    }

    fn line_height_for(&self, text: &str, size: f32, weight: Weight) -> f32 {
        // 上游警频 captionFont：中文用思源黑体，纯西文用 Roboto Condensed
        //（hhea 1900/-500，upm 2048 → 1.171875em）。
        if upstream::has_cjk(text) {
            self.line_height(size, weight)
        } else {
            (size * 1.171875).max(1.0)
        }
    }

    fn source_line_height(&self, text: &str, size: f32, weight: Weight) -> f32 {
        // 上游 sourceTicker 与正文共用 captionFont(text) 与对应 TextMetrics 行高。
        self.line_height_for(text, size, weight)
    }
}

/// 把上游状态卡的平台无关绘制指令画到 `Surface` 上（设计坐标 → 设备像素）。
struct SurfacePainter<'a> {
    surface: &'a mut Surface,
    scale: f32,
    clip_stack: Vec<[i32; 4]>,
    /// 上游警频：按段内是否含中文整段选字体（对齐 `captionFont`）。
    caption_fonts: bool,
}

const TAU: f32 = std::f32::consts::TAU;

pub(super) fn bgr(color: Color) -> [u8; 3] {
    [
        (color.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.r.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

pub(super) fn alpha_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(super) fn rect_to_device(rect: Rect, scale: f32) -> [i32; 4] {
    [
        (rect.x * scale).floor() as i32,
        (rect.y * scale).floor() as i32,
        (rect.right() * scale).ceil() as i32,
        (rect.bottom() * scale).ceil() as i32,
    ]
}

pub(super) fn intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

fn segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= f32::EPSILON {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    };
    let cx = ax + dx * t;
    let cy = ay + dy * t;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn point_in_polygon(x: f32, y: f32, points: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = points.len().saturating_sub(1);
    for (i, &(xi, yi)) in points.iter().enumerate() {
        let (xj, yj) = points[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// 圆角矩形轮廓点：上游状态卡虚线从左上角起笔，顺时针绕一圈。
pub(super) fn rounded_rect_outline(rect: Rect, radius: f32) -> Vec<(f32, f32)> {
    let r = radius.clamp(0.0, rect.w.min(rect.h) * 0.5);
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.right(), rect.bottom());
    let steps = 8;
    let mut points = vec![(x0 + r, y0), (x1 - r, y0)];
    let corners = [
        (x1 - r, y0 + r, -std::f32::consts::FRAC_PI_2),
        (x1 - r, y1 - r, 0.0),
        (x0 + r, y1 - r, std::f32::consts::FRAC_PI_2),
        (x0 + r, y0 + r, std::f32::consts::PI),
    ];
    for &(cx, cy, start) in &corners {
        for step in 0..=steps {
            let angle = start + std::f32::consts::FRAC_PI_2 * step as f32 / steps as f32;
            points.push((cx + r * angle.cos(), cy + r * angle.sin()));
        }
    }
    // 末点回到左上角切点（closePath），虚线相位由此对齐上游。
    points
}

/// 把闭合折线按 `[dash, gap]` 切成若干段连续子路径。
/// 子路径会跨过圆角顶点保持连续，由 `paint_dash` 画圆角连接；
/// 首尾在闭合点相接的 dash 会合并，避免 closePath 处出现平头接缝。
pub(super) fn dash_subpaths(
    points: &[(f32, f32)],
    dash: f32,
    gap: f32,
    closed: bool,
) -> Vec<Vec<(f32, f32)>> {
    let dist = |a: (f32, f32), b: (f32, f32)| ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for &p in points {
        if pts.last().map_or(true, |&q| dist(p, q) > 1e-5) {
            pts.push(p);
        }
    }
    if closed {
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
            if dist(first, last) > 1e-5 {
                pts.push(first);
            }
        }
    }
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0_f32);
    for pair in pts.windows(2) {
        let next = cum[cum.len() - 1] + dist(pair[0], pair[1]);
        cum.push(next);
    }
    let total = *cum.last().unwrap();
    if total <= 1e-4 {
        return Vec::new();
    }
    let dash = dash.max(0.001);
    let period = (dash + gap.max(0.0)).max(0.001);
    let point_at = |s: f32| -> (f32, f32) {
        if s <= 0.0 {
            return pts[0];
        }
        if s >= total {
            return pts[pts.len() - 1];
        }
        let mut i = 0;
        while i + 1 < cum.len() - 1 && cum[i + 1] < s {
            i += 1;
        }
        let len = (cum[i + 1] - cum[i]).max(1e-6);
        let t = ((s - cum[i]) / len).clamp(0.0, 1.0);
        (
            pts[i].0 + (pts[i + 1].0 - pts[i].0) * t,
            pts[i].1 + (pts[i + 1].1 - pts[i].1) * t,
        )
    };
    let mut paths: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cursor = 0.0_f32;
    while cursor < total - 1e-4 {
        let start = cursor;
        let end = (cursor + dash).min(total);
        let mut path = Vec::new();
        path.push(point_at(start));
        for i in 1..pts.len() - 1 {
            if cum[i] > start + 1e-4 && cum[i] < end - 1e-4 {
                path.push(pts[i]);
            }
        }
        path.push(point_at(end));
        paths.push(path);
        cursor += period;
    }
    if closed && paths.len() >= 2 {
        let seam = pts[0];
        let first_start = paths[0][0];
        let last_end = *paths.last().unwrap().last().unwrap();
        if dist(first_start, seam) < 1e-3 && dist(last_end, seam) < 1e-3 {
            let first = paths.remove(0);
            let mut last = paths.pop().unwrap();
            last.extend_from_slice(&first[1..]);
            paths.push(last);
        }
    }
    paths
}

impl SurfacePainter<'_> {
    fn current_clip(&self) -> [i32; 4] {
        *self
            .clip_stack
            .last()
            .unwrap_or(&[0, 0, self.surface.size()[0], self.surface.size()[1]])
    }

    fn apply_clip(&mut self) {
        self.surface.set_clip_rect(Some(self.current_clip()));
    }

    /// 直角实心块（状态卡底板、警频底板、分隔线等）：直接按行填充，
    /// 不走逐像素的圆角距离函数。
    fn solid_rect(&mut self, rect: Rect, color: Color) {
        let total = color.a;
        if total <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let [l, t, r, b] = rect_to_device(rect, self.scale);
        self.surface
            .fill_rect([l, t, r, b], bgr(color), alpha_byte(total));
    }

    fn paint_round_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        color: Color,
        coverage: impl Fn(f32) -> f32,
        alpha: f32,
    ) {
        let total = color.a * alpha;
        if total <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let size = self.surface.size();
        let [l, t, r, b] = rect_to_device(rect, self.scale);
        let bounds = [l - 1, t - 1, r + 1, b + 1];
        if bounds[0] >= size[0] || bounds[1] >= size[1] || bounds[2] <= 0 || bounds[3] <= 0 {
            return;
        }
        let scale = self.scale;
        let brush = bgr(color);
        let center_x = (rect.x + rect.w * 0.5) * scale;
        let center_y = (rect.y + rect.h * 0.5) * scale;
        let half_w = (rect.w * scale * 0.5).max(0.0);
        let half_h = (rect.h * scale * 0.5).max(0.0);
        let corner = (radius * scale).clamp(0.0, half_w.min(half_h));
        let inner_w = half_w - corner;
        let inner_h = half_h - corner;
        self.surface.for_each_pixel(bounds, |x, y| {
            let dx = (x as f32 + 0.5 - center_x).abs();
            let dy = (y as f32 + 0.5 - center_y).abs();
            let qx = dx - inner_w;
            let qy = dy - inner_h;
            // 与 sd_round_rect 等价，但直边和内部免掉 sqrt/powf。
            let sd = if qx <= 0.0 && qy <= 0.0 {
                qx.max(qy) - corner
            } else if qx <= 0.0 {
                qy - corner
            } else if qy <= 0.0 {
                qx - corner
            } else {
                (qx * qx + qy * qy).sqrt() - corner
            };
            let cover = coverage(sd);
            (cover > 0.0).then_some((brush, alpha_byte(total * cover)))
        });
    }

    fn paint_polyline(
        &mut self,
        points: &[(f32, f32)],
        color: Color,
        width: f32,
        coverage_scale: f32,
    ) {
        let alpha = color.a * coverage_scale;
        if alpha <= 0.0 || points.len() < 2 {
            return;
        }
        let scale = self.scale;
        let pts: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let half = (width * scale * 0.5).max(0.25);
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(x, y) in &pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let pad = half + 1.0;
        let bounds = [
            (min_x - pad).floor() as i32,
            (min_y - pad).floor() as i32,
            (max_x + pad).ceil() as i32,
            (max_y + pad).ceil() as i32,
        ];
        let brush = bgr(color);
        let segments: Vec<((f32, f32), (f32, f32))> =
            pts.windows(2).map(|pair| (pair[0], pair[1])).collect();
        self.surface.for_each_pixel(bounds, |x, y| {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut nearest = f32::INFINITY;
            for &((ax, ay), (bx, by)) in &segments {
                nearest = nearest.min(segment_distance(px, py, ax, ay, bx, by));
            }
            let cover = (half + 0.5 - nearest).clamp(0.0, 1.0);
            (cover > 0.0).then_some((brush, alpha_byte(alpha * cover)))
        });
    }

    /// 虚线段：上游 canvas 用 `lineCap = "butt"`，所以按矩形（平头）而不是圆头描。
    fn paint_dash(&mut self, points: &[(f32, f32)], color: Color, width: f32) {
        let alpha = color.a;
        if alpha <= 0.0 || points.len() < 2 {
            return;
        }
        let scale = self.scale;
        let pts: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let half = (width * scale * 0.5).max(0.25);
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for &(x, y) in &pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let pad = half + 1.0;
        let bounds = [
            (min_x - pad).floor() as i32,
            (min_y - pad).floor() as i32,
            (max_x + pad).ceil() as i32,
            (max_y + pad).ceil() as i32,
        ];
        let brush = bgr(color);
        let segments: Vec<((f32, f32), (f32, f32), (f32, f32), f32)> = pts
            .windows(2)
            .filter_map(|pair| {
                let (ax, ay) = pair[0];
                let (bx, by) = pair[1];
                let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
                (len > 0.001).then_some((
                    (ax, ay),
                    (bx, by),
                    ((bx - ax) / len, (by - ay) / len),
                    len,
                ))
            })
            .collect();
        // lineCap=butt 只在整段 dash 的两端；折线内部的顶点按 lineJoin=round 补圆。
        let joins: Vec<(f32, f32)> = pts[1..pts.len().saturating_sub(1)].to_vec();
        self.surface.for_each_pixel(bounds, |x, y| {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut nearest = f32::INFINITY;
            for &((ax, ay), _, (ux, uy), len) in &segments {
                let dx = px - ax;
                let dy = py - ay;
                let along = dx * ux + dy * uy;
                let perp = dx * -uy + dy * ux;
                let qx = (along - len * 0.5).abs() - len * 0.5;
                let qy = perp.abs() - half;
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                nearest = nearest.min(outside + qx.max(qy).min(0.0));
            }
            for &(vx, vy) in &joins {
                let dist = ((px - vx).powi(2) + (py - vy).powi(2)).sqrt();
                nearest = nearest.min(dist - half);
            }
            let cover = (0.5 - nearest).clamp(0.0, 1.0);
            (cover > 0.0).then_some((brush, alpha_byte(alpha * cover)))
        });
    }

    fn draw(&mut self, elements: &[Element]) {
        for element in elements {
            match element {
                Element::RoundRect {
                    rect,
                    radius,
                    fill,
                    stroke,
                    dash,
                } => {
                    if let Some(fill) = fill {
                        self.round_rect(*rect, *radius, Some(*fill), None, None);
                    }
                    if let Some(stroke) = stroke {
                        self.round_rect(*rect, *radius, None, Some(*stroke), *dash);
                    }
                }
                Element::Rect { rect, color } => self.rect(*rect, *color),
                Element::Polyline {
                    points,
                    color,
                    width,
                    closed,
                    alpha,
                } => self.polyline(points, *color, *width, *closed, *alpha),
                Element::Polygon {
                    points,
                    color,
                    alpha,
                } => self.polygon(points, *color, *alpha),
                Element::Circle {
                    cx,
                    cy,
                    radius,
                    fill,
                    stroke,
                    alpha,
                    start_angle,
                    end_angle,
                } => self.circle(
                    *cx,
                    *cy,
                    *radius,
                    *fill,
                    *stroke,
                    *alpha,
                    *start_angle,
                    *end_angle,
                ),
                Element::Text(run) => self.text(run),
                Element::ShadowedText { run, taps, shadow } => {
                    self.shadowed_text(run, taps, *shadow)
                }
                Element::Image { rect, name, alpha } => self.image(*rect, name, *alpha),
                Element::PushClip(rect) => self.push_clip(*rect),
                Element::PopClip => self.pop_clip(),
            }
        }
    }
    /// 带 16 层软阴影的文字：阴影由 `Surface` 烘焙成位图后一次合成，正文最后叠上去。
    /// 每个 tap 的偏移按物理像素单独四舍五入（与逐层画时各自取整的结果一致）。
    fn shadowed_text(&mut self, run: &TextRun, taps: &[ShadowTap], shadow: Color) {
        let total = run.color.a;
        if total <= 0.0
            || run.text.is_empty()
            || run.rect.w <= 0.0
            || run.rect.h <= 0.0
            || taps.is_empty()
        {
            return;
        }
        // 超预算降级第 1 级：只保留内环 8 层（0.27），砍掉外环 8 层（0.08）。
        let reduced;
        let taps: &[ShadowTap] = if shadow_level() >= 1 && taps.len() > 8 {
            reduced = taps
                .iter()
                .copied()
                .filter(|tap| tap.alpha >= 0.2)
                .collect::<Vec<_>>();
            if reduced.is_empty() {
                return;
            }
            reduced.as_slice()
        } else {
            taps
        };
        let units: Vec<u16> = run.text.encode_utf16().collect();
        if self.caption_fonts {
            self.surface.set_latin_split(!upstream::has_cjk(&run.text));
        }
        let scale = self.scale;
        let size = (run.size * scale).round().max(1.0) as i32;
        let bold = matches!(run.weight, Weight::Medium | Weight::DemiBold);
        let width_px = self.surface.text_width(&units, size, bold);
        if width_px <= 0 {
            return;
        }
        let width = width_px as f32 / scale;
        let base_x = match run.align {
            Align::Left => run.rect.x,
            Align::Center => run.rect.x + (run.rect.w - width) * 0.5,
            Align::Right => run.rect.right() - width,
        };
        let x = ((base_x + run.offset_x) * scale).round() as i32;
        let y = (run.rect.y * scale).round() as i32;
        let h = (run.rect.h * scale).round().max(size as f32) as i32;
        let flags = LEFT
            | SINGLE
            | NO_TRIM
            | if run.valign == VAlign::Middle {
                MIDDLE
            } else {
                0
            };
        // 每层阴影的物理偏移 = 「该层自己的取整位置」减去「正文的取整位置」，
        // 保证与逐层绘制时 `SurfacePainter::text` 的各自取整完全一致。
        let tap_pixels: Vec<(i32, i32, u8)> = taps
            .iter()
            .map(|tap| {
                let tx = ((base_x + run.offset_x + tap.dx) * scale).round() as i32;
                let ty = ((run.rect.y + tap.dy) * scale).round() as i32;
                let alpha = alpha_byte(total * tap.alpha * shadow.a);
                (tx - x, ty - y, alpha)
            })
            .collect();
        let brush = bgr(run.color);
        let color = [brush[0], brush[1], brush[2], alpha_byte(total)];
        let bounds = [x, y, x + width_px + 2, y + h];
        let previous = self.current_clip();
        if let Some(clip) = run.clip {
            let clip_device = intersect(previous, rect_to_device(clip, scale));
            self.surface.set_clip_rect(Some(clip_device));
        }
        let shadow_brush = bgr(shadow);
        self.surface.shadowed_text(
            &units,
            bounds,
            size,
            bold,
            flags,
            color,
            &tap_pixels,
            shadow_brush,
        );
        self.surface.set_clip_rect(Some(previous));
    }
}

impl Painter for SurfacePainter<'_> {
    fn round_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Stroke>,
        dash: Option<(f32, f32)>,
    ) {
        if let Some(fill) = fill {
            if radius <= 0.0 {
                self.solid_rect(rect, fill);
            } else {
                self.paint_round_rect(rect, radius, fill, |sd| (0.5 - sd).clamp(0.0, 1.0), 1.0);
            }
        }
        if let Some(stroke) = stroke {
            // Qt 的边框画在矩形内侧：把描边中线内缩半个线宽。
            let inset = stroke.width * 0.5;
            let stroke_rect = Rect::new(
                rect.x + inset,
                rect.y + inset,
                (rect.w - stroke.width).max(0.0),
                (rect.h - stroke.width).max(0.0),
            );
            let stroke_radius = (radius - inset).max(0.0);
            if let Some((dash, gap)) = dash {
                let points = rounded_rect_outline(stroke_rect, stroke_radius);
                for path in dash_subpaths(&points, dash, gap, true) {
                    if path.len() >= 2 {
                        self.paint_dash(&path, stroke.color, stroke.width);
                    }
                }
            } else {
                let half = (stroke.width * self.scale * 0.5).max(0.5);
                self.paint_round_rect(
                    stroke_rect,
                    stroke_radius,
                    stroke.color,
                    move |sd| (half + 0.5 - sd.abs()).clamp(0.0, 1.0),
                    1.0,
                );
            }
        }
    }

    fn rect(&mut self, rect: Rect, color: Color) {
        self.solid_rect(rect, color);
    }

    fn polyline(
        &mut self,
        points: &[(f32, f32)],
        color: Color,
        width: f32,
        closed: bool,
        alpha: f32,
    ) {
        if closed && points.len() > 2 {
            let mut all = points.to_vec();
            all.push(points[0]);
            self.paint_polyline(&all, color, width, alpha);
        } else {
            self.paint_polyline(points, color, width, alpha);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], color: Color, alpha: f32) {
        let total = color.a * alpha;
        if total <= 0.0 || points.len() < 3 {
            return;
        }
        let scale = self.scale;
        let pts: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(x, y) in &pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let bounds = [
            (min_x - 1.0).floor() as i32,
            (min_y - 1.0).floor() as i32,
            (max_x + 1.0).ceil() as i32,
            (max_y + 1.0).ceil() as i32,
        ];
        let brush = bgr(color);
        self.surface.for_each_pixel(bounds, |x, y| {
            let mut hits = 0u8;
            for oy in 0..2 {
                for ox in 0..2 {
                    let sx = x as f32 + 0.25 + 0.5 * ox as f32;
                    let sy = y as f32 + 0.25 + 0.5 * oy as f32;
                    if point_in_polygon(sx, sy, &pts) {
                        hits += 1;
                    }
                }
            }
            (hits > 0).then_some((brush, alpha_byte(total * f32::from(hits) / 4.0)))
        });
    }

    fn circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Stroke>,
        alpha: f32,
        start_angle: f32,
        end_angle: f32,
    ) {
        if radius <= 0.0 {
            return;
        }
        let scale = self.scale;
        let dcx = cx * scale;
        let dcy = cy * scale;
        let dr = radius * scale;
        let full = (end_angle - start_angle).abs() >= TAU - 0.001;
        let start = start_angle.rem_euclid(TAU);
        let span = (end_angle - start_angle).rem_euclid(TAU);
        let in_arc = move |dx: f32, dy: f32| -> bool {
            if full {
                return true;
            }
            let angle = dy.atan2(dx).rem_euclid(TAU);
            (angle - start).rem_euclid(TAU) <= span
        };
        if let Some(fill) = fill {
            let total = fill.a * alpha;
            if total > 0.0 {
                let brush = bgr(fill);
                let bounds = [
                    (dcx - dr - 1.0).floor() as i32,
                    (dcy - dr - 1.0).floor() as i32,
                    (dcx + dr + 1.0).ceil() as i32,
                    (dcy + dr + 1.0).ceil() as i32,
                ];
                self.surface.for_each_pixel(bounds, |x, y| {
                    let dx = x as f32 + 0.5 - dcx;
                    let dy = y as f32 + 0.5 - dcy;
                    if !in_arc(dx, dy) {
                        return None;
                    }
                    let dist = (dx * dx + dy * dy).sqrt();
                    let cover = (dr + 0.5 - dist).clamp(0.0, 1.0);
                    (cover > 0.0).then_some((brush, alpha_byte(total * cover)))
                });
            }
        }
        if let Some(stroke) = stroke {
            let total = stroke.color.a * alpha;
            if total > 0.0 {
                let half = (stroke.width * scale * 0.5).max(0.5);
                let brush = bgr(stroke.color);
                let pad = half + 1.0;
                let bounds = [
                    (dcx - dr - pad).floor() as i32,
                    (dcy - dr - pad).floor() as i32,
                    (dcx + dr + pad).ceil() as i32,
                    (dcy + dr + pad).ceil() as i32,
                ];
                self.surface.for_each_pixel(bounds, |x, y| {
                    let dx = x as f32 + 0.5 - dcx;
                    let dy = y as f32 + 0.5 - dcy;
                    if !in_arc(dx, dy) {
                        return None;
                    }
                    let dist = (dx * dx + dy * dy).sqrt();
                    let cover = (half + 0.5 - (dist - dr).abs()).clamp(0.0, 1.0);
                    (cover > 0.0).then_some((brush, alpha_byte(total * cover)))
                });
            }
        }
    }

    fn text(&mut self, run: &TextRun) {
        let total = run.color.a;
        if total <= 0.0 || run.text.is_empty() || run.rect.w <= 0.0 || run.rect.h <= 0.0 {
            return;
        }
        let units: Vec<u16> = run.text.encode_utf16().collect();
        if self.caption_fonts {
            self.surface.set_latin_split(!upstream::has_cjk(&run.text));
        }
        let scale = self.scale;
        let size = (run.size * scale).round().max(1.0) as i32;
        let bold = matches!(run.weight, Weight::Medium | Weight::DemiBold);
        let width_px = self.surface.text_width(&units, size, bold);
        if width_px <= 0 {
            return;
        }
        let width = width_px as f32 / scale;
        let base_x = match run.align {
            Align::Left => run.rect.x,
            Align::Center => run.rect.x + (run.rect.w - width) * 0.5,
            Align::Right => run.rect.right() - width,
        };
        let x = ((base_x + run.offset_x) * scale).round() as i32;
        let y = (run.rect.y * scale).round() as i32;
        let h = (run.rect.h * scale).round().max(size as f32) as i32;
        let flags = LEFT
            | SINGLE
            | NO_TRIM
            | if run.valign == VAlign::Middle {
                MIDDLE
            } else {
                0
            };
        let brush = bgr(run.color);
        let color = [brush[0], brush[1], brush[2], alpha_byte(total)];
        let bounds = [x, y, x + width_px + 2, y + h];
        let previous = self.current_clip();
        if let Some(clip) = run.clip {
            let clip_device = intersect(previous, rect_to_device(clip, scale));
            self.surface.set_clip_rect(Some(clip_device));
        }
        self.surface
            .plain_text(&units, bounds, size, bold, flags, color);
        self.surface.set_clip_rect(Some(previous));
    }

    fn image(&mut self, rect: Rect, name: &str, alpha: f32) {
        use upstream::icon_rgba;
        if alpha <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let Some(data) = icon_rgba(name) else {
            return;
        };
        let scale = self.scale;
        let left = rect.x * scale;
        let top = rect.y * scale;
        let width = rect.w * scale;
        let height = rect.h * scale;
        let bounds = [
            left.floor() as i32,
            top.floor() as i32,
            (left + width).ceil() as i32,
            (top + height).ceil() as i32,
        ];
        let size = 40.0_f32;
        let sample = |x: i32, y: i32| -> [f32; 4] {
            let u = (x as f32 + 0.5 - left) / width * size - 0.5;
            let v = (y as f32 + 0.5 - top) / height * size - 0.5;
            let x0 = u.floor() as i32;
            let y0 = v.floor() as i32;
            let fx = u - x0 as f32;
            let fy = v - y0 as f32;
            let mut out = [0.0_f32; 4];
            for (dy, wy) in [(0, 1.0 - fy), (1, fy)] {
                for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
                    let sx = (x0 + dx).clamp(0, size as i32 - 1) as usize;
                    let sy = (y0 + dy).clamp(0, size as i32 - 1) as usize;
                    let index = (sy * size as usize + sx) * 4;
                    let weight = wx * wy;
                    for channel in 0..4 {
                        out[channel] += f32::from(data[index + channel]) * weight;
                    }
                }
            }
            out
        };
        self.surface.for_each_pixel(bounds, |x, y| {
            let pixel = sample(x, y);
            let a = (pixel[3] / 255.0) * alpha;
            if a <= 0.002 {
                return None;
            }
            Some((
                [
                    pixel[2].clamp(0.0, 255.0) as u8,
                    pixel[1].clamp(0.0, 255.0) as u8,
                    pixel[0].clamp(0.0, 255.0) as u8,
                ],
                alpha_byte(a),
            ))
        });
    }

    fn push_clip(&mut self, rect: Rect) {
        let device = rect_to_device(rect, self.scale);
        let next = intersect(self.current_clip(), device);
        self.clip_stack.push(next);
        self.apply_clip();
    }

    fn pop_clip(&mut self) {
        if self.clip_stack.len() > 1 {
            self.clip_stack.pop();
        }
        self.apply_clip();
    }
}

#[cfg(test)]
mod police_card_text_tests {
    use super::*;

    #[test]
    fn an_older_broadcast_row_is_dimmed_but_keeps_its_colours() {
        // 压暗只动 alpha，三个颜色通道保持原样。
        assert_eq!(scale_alpha([10, 200, 30, 255], 70), [10, 200, 30, 70]);
        assert_eq!(scale_alpha([10, 200, 30, 128], 0), [10, 200, 30, 0]);
    }

    #[test]
    fn npc_budget_counts_edge_gaps_and_group_headers() {
        // 每块扣行高 +（组首行的）18px 标题 + 与上一块的 6px 间距——和
        // `dialogue_stack_height` / `draw_dialogue_stack` 同一口径，否则选了
        // 放不下的块，最下面的当前句会被画到面板外。
        let (mut budget, mut blocks) = (300, 0);
        assert!(npc_block_fits(&mut budget, &mut blocks, 30, false, 6));
        assert_eq!(budget, 270, "first block has no gap");
        assert!(npc_block_fits(&mut budget, &mut blocks, 30, false, 6));
        assert_eq!(budget, 234, "second block pays the 6px gap");
        assert!(npc_block_fits(&mut budget, &mut blocks, 30, true, 6));
        assert_eq!(budget, 180, "group header costs 18px on top of gap");
        // 第一个块就带组标题时也要扣标题；放不下时不扣预算、不计数。
        let (mut budget, mut blocks) = (40, 0);
        assert!(!npc_block_fits(&mut budget, &mut blocks, 30, true, 6));
        assert_eq!((budget, blocks), (40, 0));
        assert!(npc_block_fits(&mut budget, &mut blocks, 30, false, 6));
        assert_eq!((budget, blocks), (10, 1));
    }

    #[test]
    fn narrow_cards_keep_the_font_size_and_scroll_labels_and_times() -> Result<()> {
        use crate::police_status::display_model::{DisplayTime, TimeKind};
        let mut card = card_with_long_facts(1);
        // 长段名 + 时间桶：窄卡上最容易把段名 / 时间桶缩字或截成「…」。
        if let Some(block) = card.blocks.first_mut() {
            block.label = "未归属特征现场目击".to_string();
            if let Some(line) = block.lines.first_mut() {
                line.time = Some(DisplayTime {
                    reference_at: 0.0,
                    kind: TimeKind::LastReport,
                    bucket_text: "4分40秒前".to_string(),
                });
            }
        }
        let mut surface = Surface::new(170, 300)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let content_width = 170 - 2 * layout.padding;
        // 字号不缩：段名和时间列都用样式里定的字号（放不下走马灯）。
        assert_eq!(
            layout.label_size,
            panel.prefix_size.min((content_width / 2).max(1))
        );
        assert_eq!(layout.age_size, panel.secondary_size);
        let label = &layout.labels[0];
        let natural = surface.text_width(label, layout.label_size, true);
        let cap = (content_width / 2).max(1);
        let column = (natural + layout.line_gap).min(cap);
        assert_eq!(layout.label_columns[0], column);
        assert_eq!(
            layout.label_overflow[0],
            (natural - (column - layout.line_gap)).max(0)
        );
        // 时间列：同样是「字号不动 + 记溢出」，不是缩字号也不是省略号。
        let CardBody::Line(value) = &layout.rows[0].body else {
            panic!("第一行是正文行");
        };
        let bucket = surface.text_width(&encode("4分40秒前"), layout.age_size, false);
        assert_eq!(
            value.age_overflow,
            (bucket - (layout.age_column_width - layout.gap).max(1)).max(0)
        );
        if layout.label_overflow[0] > 0 || value.age_overflow > 0 {
            assert!(layout.has_ticker(), "有溢出就要让卡片持续重画（走马灯）");
        }
        Ok(())
    }

    #[test]
    fn ticker_pauses_then_scrolls_the_whole_overflow_and_loops() {        let overflow = 96; // 48px/s → 2.0 秒滚完
        assert_eq!(ticker_offset(0, Duration::from_secs(5)), 0);
        // 开头停 1.2 秒看行首。
        assert_eq!(ticker_offset(overflow, Duration::from_millis(500)), 0);
        assert_eq!(ticker_offset(overflow, Duration::from_millis(1200)), 0);
        // 匀速滚过超出的宽度：中点一半、终点正好滚完（不截断，整行都能看到）。
        assert_eq!(
            ticker_offset(overflow, Duration::from_millis(1200 + 1000)),
            48
        );
        assert_eq!(
            ticker_offset(overflow, Duration::from_millis(1200 + 2000)),
            overflow
        );
        // 结尾停 1.8 秒看行尾，然后从头循环。
        assert_eq!(
            ticker_offset(overflow, Duration::from_millis(1200 + 2500)),
            overflow
        );
        let cycle = 1.2 + 2.0 + 1.8;
        assert_eq!(
            ticker_offset(overflow, Duration::from_secs_f64(cycle + 0.3)),
            0
        );
    }

    #[test]
    fn overlong_card_lines_stay_one_row_with_overflow_instead_of_wrapping() -> Result<()> {
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let card = card_with_long_facts(2);
        let layout = CardLayout::measure(&mut surface, panel, &card);
        // 两条长情报各占一行（不再各折成好几行把卡片撑高、挤到后几页）。
        assert_eq!(layout.rows.len(), 2, "每条情报一行");
        let text = "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下";
        for row in &layout.rows {
            match &row.body {
                CardBody::Line(value) => {
                    // 文字一个字都不少（不截断），放不下的部分走 overflow 横向滚。
                    assert_eq!(String::from_utf16_lossy(&value.text), text);
                    assert!(value.overflow > 0, "窄卡下应记下超出的宽度");
                    assert!(row_has_ticker(row));
                }
                CardBody::Pair(..) => panic!("这条情报应是单列"),
            }
        }
        Ok(())
    }

    /// 折行的分段文本不能把前面的文字重复带入后续行（截图里卡头曾出现两遍
    /// 「上次通报：区域警戒 · 已掌握目标特征」）。
    #[test]
    fn wrapped_spans_do_not_repeat_earlier_text() -> Result<()> {
        use crate::police_status::display_model::{DisplaySpan, DisplayTime, TimeKind};
        use crate::police_status::lifecycle::Freshness;
        let span = |id: &str, text: &str| DisplaySpan {
            id: id.to_string(),
            fact_refs: vec!["fact/1".to_string()],
            text: text.to_string(),
            tone: Tone::Primary,
            freshness: Freshness::Fresh,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        let mut surface = Surface::new(180, 160)?;
        let heading = "上次通报：区域警戒 · 已掌握目标特征";
        let time = DisplayTime {
            bucket_text: "1小时前".to_string(),
            kind: TimeKind::LastReport,
            reference_at: 0.0,
        };
        // 宽度小于标题全宽、大于单个字：必须折行。
        let heading_width = surface.text_width(&encode(heading), 20, true) / 2 + 40;
        let rows = CardText::measure_spans(
            &mut surface,
            &[span("heading/s0", heading)],
            Some(&time),
            heading_width,
            [20, 12],
            60,
            0,
        );
        assert!(rows.len() > 1, "narrow heading must wrap");
        let joined: String = rows
            .iter()
            .map(|row| String::from_utf16_lossy(&row.text))
            .collect();
        // 折行可能在换行处吞掉一个空白（排版常规行为），比较时忽略空白；
        // 重复文字会让忽略空白后的长度与计数都对不上。
        let without_space =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };
        assert_eq!(
            without_space(&joined),
            without_space(heading),
            "wrapped rows must not duplicate text"
        );
        assert_eq!(joined.matches("上次通报").count(), 1);

        // 多段正文同样不能重复。
        let mut surface = Surface::new(160, 160)?;
        let spans = [
            span("scene/s0", "驾驶"),
            span("scene/s1", "亮色超级跑车 · 向北行驶在很长很长的街道上"),
        ];
        let body_width = surface.text_width(&encode("亮色超级跑车向北"), 18, false);
        let rows = CardText::measure_spans(&mut surface, &spans, None, body_width, [18, 12], 0, 0);
        assert!(rows.len() > 1);
        let joined: String = rows
            .iter()
            .map(|row| String::from_utf16_lossy(&row.text))
            .collect();
        assert_eq!(
            without_space(&joined),
            without_space("驾驶亮色超级跑车 · 向北行驶在很长很长的街道上")
        );
        assert_eq!(joined.matches("驾驶").count(), 1);
        assert_eq!(joined.matches("超级跑车").count(), 1);
        Ok(())
    }

    #[test]
    fn an_oversized_report_carries_its_full_text_to_additional_rows() -> Result<()> {
        let mut surface = Surface::new(120, 160)?;
        let text = "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下";
        let width = 120;
        let font = 20;
        let page_height = surface.measure(&encode("警情"), width, font, false, LEFT | WRAP);
        let rows =
            CardText::measure_rows(&mut surface, text, None, width, [font, 12], 0, page_height);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.height <= page_height));
        let text_from_rows: Vec<_> = rows.into_iter().flat_map(|row| row.text).collect();
        assert_eq!(text_from_rows, encode(text));
        Ok(())
    }

    /// 一张卡里有 `count` 条很长的事实（每条都会折行）。
    fn card_with_long_facts(count: usize) -> DisplayCard {
        use crate::police_status::display_model::{
            BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplaySpan,
            Layout as BlockLayout,
        };
        use crate::police_status::lifecycle::Freshness;
        let span = |index: usize| DisplaySpan {
            id: format!("scene/fact/{index}/s0"),
            fact_refs: vec![format!("fact/{index}")],
            text: "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下".to_string(),
            tone: Tone::Primary,
            freshness: Freshness::Fresh,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        let lines = (0..count)
            .map(|index| DisplayLine {
                id: format!("scene/fact/{index}"),
                spans: vec![span(index)],
                time: None,
                age: None,
                priority: 0,
            })
            .collect();
        DisplayCard {
            incident_epoch: "round-1".to_string(),
            heading: DisplayHeading {
                spans: Vec::new(),
                tone: Tone::Primary,
                time: None,
            },
            blocks: vec![DisplayBlock {
                id: "scene".to_string(),
                kind: BlockKind::Scene,
                label: "现场".to_string(),
                priority: 0,
                layout: BlockLayout::Rows,
                lines,
                people: Vec::new(),
            }],
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        }
    }

    /// 一张只含重大事件的卡：标题 + 事件行。
    fn card_with_event_line() -> DisplayCard {
        use crate::police_status::display_model::{
            BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplaySpan,
            Layout as BlockLayout,
        };
        use crate::police_status::lifecycle::Freshness;
        let span = |id: &str, text: &str, tone: Tone| DisplaySpan {
            id: id.to_string(),
            fact_refs: Vec::new(),
            text: text.to_string(),
            tone,
            freshness: Freshness::Fresh,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        DisplayCard {
            incident_epoch: "round-1".to_string(),
            heading: DisplayHeading {
                spans: vec![span("heading/s0", "警情动态", Tone::Primary)],
                tone: Tone::Primary,
                time: None,
            },
            blocks: vec![DisplayBlock {
                id: "event".to_string(),
                kind: BlockKind::Event,
                label: "事件".to_string(),
                priority: 0,
                layout: BlockLayout::Rows,
                lines: vec![DisplayLine {
                    id: "event/fact".to_string(),
                    spans: vec![span("event/fact/s0", "警员倒地", Tone::ThreatConfirmed)],
                    time: None,
                    age: None,
                    priority: 0,
                }],
                people: Vec::new(),
            }],
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        }
    }

    /// 重大事件只画一行，而且不会变成第二个卡头。
    ///
    /// 以前还有一个 `police_alert` 独立窗口，把同一行当卡头标题再画一次；
    /// 它的横幅正好压在卡标题行上（banner y=154..242 对卡标题行 y=152..182），
    /// 屏幕上于是同时出现两个标题。现在警情只有一个渲染窗口，事件归卡内所有。
    #[test]
    fn the_major_event_line_is_drawn_once_inside_the_card() -> Result<()> {
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let card = card_with_event_line();
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let (rows, _) = layout.visible(layout.height());
        let hits = rows
            .iter()
            .filter(|&&index| row_text(&layout.rows[index]).contains("警员倒地"))
            .count();
        assert_eq!(hits, 1, "重大事件在卡内只应画一行");
        // 事件文字不能出现在卡头：卡头是状态句，事件只做正文的第一行。
        for text in &layout.heading {
            assert!(!String::from_utf16_lossy(&text.text).contains("警员倒地"));
        }
        Ok(())
    }

    /// 单人（以及任何非双列）人物块必须画出摘要行、人名和全部人物事实行。
    /// 实机截图里「报了人物情况但卡片没显示」的根因是：人物块只在双列分支
    /// 和窄屏分支里读取 `block.people`，单人宽屏直接掉到只读 `block.lines`
    /// 的通用分支，整个人物内容被静默丢弃。
    #[test]
    fn a_single_person_block_draws_summary_name_and_fact_lines() -> Result<()> {
        use crate::police_status::display_model::{
            BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplayPerson, DisplaySpan,
            Layout as BlockLayout,
        };
        use crate::police_status::lifecycle::Freshness;
        let span = |id: &str, text: &str, fact: &str| DisplaySpan {
            id: id.to_string(),
            fact_refs: vec![fact.to_string()],
            text: text.to_string(),
            tone: Tone::Primary,
            freshness: Freshness::Fresh,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        let line = |id: &str, text: &str, fact: &str| DisplayLine {
            id: id.to_string(),
            spans: vec![span(&format!("{id}/s0"), text, fact)],
            time: None,
            age: None,
            priority: 0,
        };
        let card = DisplayCard {
            incident_epoch: "round-1".to_string(),
            heading: DisplayHeading {
                spans: vec![span("heading/s0", "区域警戒", "heading")],
                tone: Tone::Primary,
                time: None,
            },
            blocks: vec![DisplayBlock {
                id: "people".to_string(),
                kind: BlockKind::People,
                label: String::new(),
                priority: 0,
                layout: BlockLayout::Rows,
                lines: vec![line("people/suspects/1", "1 名嫌犯", "suspects")],
                people: vec![DisplayPerson {
                    subject_id: "suspect_a".to_string(),
                    label: "马库斯".to_string(),
                    lines: vec![
                        line(
                            "person/suspect_a/appearance",
                            "30多岁，白人男性，金色短发",
                            "appearance",
                        ),
                        line("person/suspect_a/threat", "上次通报：持械", "threat"),
                    ],
                }],
            }],
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        };
        let mut surface = Surface::new(420, 260)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let (rows, remaining) = layout.visible(layout.height());
        assert_eq!(remaining, 0);
        let texts: Vec<String> = rows
            .iter()
            .map(|&index| row_text(&layout.rows[index]))
            .collect();
        for expected in [
            "1 名嫌犯",
            "马库斯",
            "30多岁，白人男性，金色短发",
            "上次通报：持械",
        ] {
            assert!(
                texts.iter().any(|text| text.contains(expected)),
                "missing {expected:?} in {texts:?}"
            );
        }
        Ok(())
    }

    /// 双列排版不能吃掉人数/身份摘要行；窄屏回退单列时同样完整。
    #[test]
    fn a_two_person_grid_keeps_summary_and_both_people() -> Result<()> {
        use crate::police_status::display_model::{
            BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplayPerson, DisplaySpan,
            Layout as BlockLayout,
        };
        use crate::police_status::lifecycle::Freshness;
        let span = |id: &str, text: &str, fact: &str| DisplaySpan {
            id: id.to_string(),
            fact_refs: vec![fact.to_string()],
            text: text.to_string(),
            tone: Tone::Primary,
            freshness: Freshness::Fresh,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        let line = |id: &str, text: &str, fact: &str| DisplayLine {
            id: id.to_string(),
            spans: vec![span(&format!("{id}/s0"), text, fact)],
            time: None,
            age: None,
            priority: 0,
        };
        let card = DisplayCard {
            incident_epoch: "round-1".to_string(),
            heading: DisplayHeading {
                spans: vec![span("heading/s0", "区域警戒", "heading")],
                tone: Tone::Primary,
                time: None,
            },
            blocks: vec![DisplayBlock {
                id: "people".to_string(),
                kind: BlockKind::People,
                label: String::new(),
                priority: 0,
                layout: BlockLayout::PeopleGrid,
                lines: vec![line("people/suspects/1", "2 名嫌犯", "suspects")],
                people: vec![
                    DisplayPerson {
                        subject_id: "suspect_a".to_string(),
                        label: "马库斯".to_string(),
                        lines: vec![line("person/suspect_a/clothing", "棕色开衫", "a")],
                    },
                    DisplayPerson {
                        subject_id: "suspect_b".to_string(),
                        label: "莉娜".to_string(),
                        lines: vec![line("person/suspect_b/clothing", "红色夹克", "b")],
                    },
                ],
            }],
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        };
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        for width in [420, 190] {
            let mut surface = Surface::new(width, 260)?;
            let layout = CardLayout::measure(&mut surface, panel, &card);
            let (rows, remaining) = layout.visible(layout.height());
            assert_eq!(remaining, 0, "width {width}");
            let texts: Vec<String> = rows
                .iter()
                .map(|&index| row_text(&layout.rows[index]))
                .collect();
            for expected in ["2 名嫌犯", "马库斯", "莉娜", "棕色开衫", "红色夹克"] {
                assert!(
                    texts.iter().any(|text| text.contains(expected)),
                    "width {width}: missing {expected:?} in {texts:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn the_remaining_count_counts_facts_not_visual_rows() -> Result<()> {
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceRadio,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let facts = 4;
        let card = card_with_long_facts(facts);
        let layout = CardLayout::measure(&mut surface, panel, &card);
        // 只够放两条情报的高度：折行后的视觉行远多于两条。
        let (rows, remaining) = layout.visible(150);
        assert!(remaining > 0, "放不下时必须有「还有 N 条」");
        let mut shown: std::collections::BTreeMap<u64, usize> = Default::default();
        for &index in &rows {
            *shown.entry(layout.rows[index].line).or_default() += 1;
        }
        // N 数的是情报条数：显示了几条情报，剩下就是几条。
        assert_eq!(remaining, facts - shown.len());
        // 整条裁剪：一条情报要么整条显示，要么整条不显示。
        for (line, count) in &shown {
            let total = layout.rows.iter().filter(|row| row.line == *line).count();
            assert_eq!(*count, total, "一条情报不能只显示一半");
        }
        Ok(())
    }

    /// 「更新于」跟整卡最近一次有效通报走，不跟标题信号自己的时间走。
    #[test]
    fn the_updated_at_label_follows_the_last_report() -> Result<()> {
        use crate::police_status::display_model::{DisplayTime, TimeKind};
        let mut card = card_with_event_line();
        // 标题对应 100 秒的信号（模型里是 LastObservation），但 105 秒又来了
        // 一次有效通报；「更新于」应显示 107 - 105 = 2 秒 → 刚刚。
        card.heading.time = Some(DisplayTime {
            reference_at: 100.0,
            kind: TimeKind::LastObservation,
            bucket_text: "20秒前".to_string(),
        });
        card.last_effective_report_at = Some(105.0);
        card.built_at = 107.0;
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let age = String::from_utf16_lossy(&layout.heading[0].age);
        assert_eq!(age, "更新于 刚刚");
        Ok(())
    }

    /// 放不下的情报分到后几页，每一条都能轮到；第一页仍是原来的优先级取舍。
    #[test]
    fn folded_facts_rotate_across_pages() -> Result<()> {
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceRadio,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let card = card_with_long_facts(4);
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let groups = layout.groups();
        let pages = layout.pages(150, &groups);
        assert!(pages.len() > 1, "四条情报放不下时应分成多页");
        let mut seen: Vec<usize> = pages.iter().flatten().copied().collect();
        seen.sort_unstable();
        assert_eq!(
            seen,
            (0..groups.len()).collect::<Vec<_>>(),
            "每一条情报都要能轮到"
        );
        let (rows, remaining) = layout.visible(150);
        let mut first: Vec<usize> = pages[0]
            .iter()
            .flat_map(|&group| groups[group].rows.iter().copied())
            .collect();
        let mut shown = rows;
        first.sort_unstable();
        shown.sort_unstable();
        assert_eq!(first, shown);
        assert_eq!(remaining, groups.len() - pages[0].len());
        Ok(())
    }

    /// 事件过期后收成标题下的「此前 · …」小字：独立一行、非粗体、小于主标题。
    #[test]
    fn an_archived_event_is_a_small_note_under_the_heading() -> Result<()> {
        use crate::police_status::display_model::{
            BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplaySpan,
            Layout as BlockLayout, HEADING_ARCHIVED_EVENT_ID,
        };
        use crate::police_status::lifecycle::Freshness;
        let span = |id: &str, text: &str, tone: Tone| DisplaySpan {
            id: id.to_string(),
            fact_refs: Vec::new(),
            text: text.to_string(),
            tone,
            freshness: Freshness::Historical,
            certainty: crate::police_status::fact_view::Certainty::Confirmed,
            semantic_revision: 0,
            component: String::new(),
            component_revision: 0,
            last_changed_at: 0.0,
        };
        let card = DisplayCard {
            incident_epoch: "round-1".to_string(),
            heading: DisplayHeading {
                spans: vec![
                    span("heading/s0", "区域警戒 · 目标特征未知", Tone::Search),
                    span(
                        HEADING_ARCHIVED_EVENT_ID,
                        "此前 · 北岸大桥发生枪击",
                        Tone::Historical,
                    ),
                ],
                tone: Tone::Search,
                time: None,
            },
            blocks: vec![DisplayBlock {
                id: "scene".to_string(),
                kind: BlockKind::Scene,
                label: String::new(),
                priority: 0,
                layout: BlockLayout::Rows,
                lines: vec![DisplayLine {
                    id: "scene/0".to_string(),
                    spans: vec![span("scene/0/s0", "北岸大桥 · 东侧车道", Tone::Primary)],
                    time: None,
                    age: None,
                    priority: 0,
                }],
                people: Vec::new(),
            }],
            last_effective_report_at: None,
            next_temporal_change_at: None,
            built_at: 0.0,
            collapse_at: None,
            fact_revision: 0,
        };
        let mut surface = Surface::new(360, 220)?;
        let panel = HudPanel::place(
            Module::PoliceStatus,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let layout = CardLayout::measure(&mut surface, panel, &card);
        let last_index = layout.heading.len() - 1;
        assert!(
            layout.heading_note_start <= last_index,
            "「此前」应有自己的一行"
        );
        assert_eq!(
            String::from_utf16_lossy(&layout.heading[last_index].text),
            "此前 · 北岸大桥发生枪击"
        );
        assert!(layout.heading_sizes[last_index] < layout.title_size);
        assert_eq!(
            layout.heading_sizes[last_index],
            layout.heading_sizes[layout.heading_subtitle_start]
        );
        Ok(())
    }

    #[test]
    fn long_bilingual_broadcast_keeps_both_languages_in_complete_pages() -> Result<()> {
        let mut surface = Surface::new(150, 108)?;
        let panel = HudPanel::place(
            Module::PoliceRadio,
            [1920, 1080],
            &Settings::default(),
            None,
        );
        let caption = sample_caption(
            "最后目击在码头北侧穿过停车场经过旧货仓继续往东前往桥下",
            "Last seen at the north side of the docks continuing east across the parking lot under the bridge",
            "dispatch",
        );
        let rows = BroadcastRow::fit(&mut surface, &caption, Display::Bilingual, panel, 58);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.height() <= 58));
        let normalized = |text: &str| {
            text.chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
        };
        let primary: Vec<_> = rows
            .iter()
            .flat_map(|row| row.primary.iter().copied())
            .collect();
        let original: Vec<_> = rows
            .iter()
            .flat_map(|row| row.original.iter().copied())
            .collect();
        assert_eq!(
            normalized(&String::from_utf16_lossy(&primary)),
            normalized(&caption.cue.translation)
        );
        assert_eq!(
            normalized(&String::from_utf16_lossy(&original)),
            normalized(&caption.cue.source)
        );
        Ok(())
    }
}

struct CardRow {
    /// 这一行属于哪个显示块（块间距与段名缩进都按它算）。
    block: usize,
    /// 稳定指纹：片段的稳定 ID + 语义修订号；时间桶与年龄都不参与（D12）。
    /// 这一行的身份：背后的事实（人物行是主体）。用来判断"这一行是不是真的
    /// 被删了"——行号会变，事实身份不会（方案 V4 §04.3 / E02）。
    identity: u64,
    /// 这行属于哪一条逻辑情报：一条 `DisplayLine` 折成几行仍然是同一条情报。
    /// 裁剪和「还有 N 条」都按情报算，不按视觉行算（方案 V4 §04.3 / E16）。
    line: u64,
    /// 这条情报的重要程度（数字小的更重要）。
    priority: u8,
    /// 段名画在本块第一行左边的缩进列里。
    label: bool,
    body: CardBody,
}

/// 一组属于同一条情报的视觉行。
struct CardGroup {
    line: u64,
    priority: u8,
    rows: Vec<usize>,
    height: i32,
}

/// 一行正文。
enum CardBody {
    /// 单列一行。
    Line(CardText),
    /// 人物双列：同一行的两个人并排。
    Pair(Option<CardText>, Option<CardText>),
}

/// 取一行的纯文字（渲染端存的是 UTF-16）。
fn row_text(row: &CardRow) -> String {
    match &row.body {
        CardBody::Line(value) => String::from_utf16_lossy(&value.text),
        CardBody::Pair(left, right) => {
            let mut text = left
                .as_ref()
                .map(|value| String::from_utf16_lossy(&value.text))
                .unwrap_or_default();
            if let Some(value) = right {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&String::from_utf16_lossy(&value.text));
            }
            text
        }
    }
}

impl CardBody {
    fn height(&self) -> i32 {
        match self {
            Self::Line(value) => value.height,
            Self::Pair(left, right) => left
                .as_ref()
                .map_or(0, |value| value.height)
                .max(right.as_ref().map_or(0, |value| value.height)),
        }
    }
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x100_0000_01b3);
    }
}

/// 一行的身份：它背后是哪些事实。
///
/// 只看事实身份，不看修订号、不看文字、不看行号。前面插入一行、或者事实内容
/// 被改写，这一行的身份都不变——所以"这一行是不是真的被删了"只能靠它判断，
/// 不能靠行序号，也不能靠"上一帧有没有画出来"（方案 V4 §04.3 / E02）。
fn row_identity(spans: &[DisplaySpan]) -> u64 {
    let mut facts: Vec<&str> = spans
        .iter()
        .flat_map(|span| span.fact_refs.iter().map(String::as_str))
        .collect();
    facts.sort_unstable();
    facts.dedup();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if facts.is_empty() {
        // 没有事实身份的行（只有标题会这样）退回用片段 ID。
        for span in spans {
            hash_bytes(&mut hash, span.id.as_bytes());
        }
    } else {
        for fact in facts {
            hash_bytes(&mut hash, fact.as_bytes());
        }
    }
    hash
}

/// 片段的淡入与高亮（§09.2）：新出现的片段 150ms 淡入，刚变化的片段 700ms
/// 亮一档。没有动画记录就按完全不透明画。
fn fragment_ink(base: [u8; 4], age: Option<Duration>) -> [u8; 4] {
    let Some(age) = age else {
        return base;
    };
    let appear = ui_motion::alpha(ui_motion::fade_in(
        age.as_secs_f32() / CARD_APPEAR.as_secs_f32(),
    ));
    let scaled = scale_alpha(base, appear);
    if age >= CARD_HIGHLIGHT {
        return scaled;
    }
    let highlight = (60.0 * ui_motion::fade_out(age.as_secs_f32() / CARD_HIGHLIGHT.as_secs_f32()))
        .round() as u8;
    if highlight == 0 {
        scaled
    } else {
        // 255 透明度的文字再加 alpha 上限仍是 255，画面上完全看不见高亮。
        // 改为短暂提升 RGB 亮度（等比放大，保留色相；威胁/支援语义色不变），
        // 峰值 +60/255 ≈ 24%（方案 V4 §09.2 / T24）。
        let lift = |channel: u8| -> u8 {
            let value = u16::from(channel);
            let boosted = value + value * u16::from(highlight) / 255;
            boosted.min(255) as u8
        };
        [lift(scaled[0]), lift(scaled[1]), lift(scaled[2]), scaled[3]]
    }
}

/// 单个片段的动画键（事实身份 + 修订号；没有事实身份时退回片段 ID）。
fn fragment_key(span: &DisplaySpan) -> u64 {
    row_revision(std::slice::from_ref(span))
}

/// 片段动画键：事实身份 + 语义修订号 + 组件身份 + 组件修订号。
///
/// 事实内容被改写时修订号会变，键就变，这一段重新走一次淡入和高亮；只是年龄
/// 增长、只是时间桶走动，键不变，不会重播动画（方案 V4 §04.2 / E17）。
/// U04：同一事实的不同组件片段各带自己的组件身份与修订号，只让真正变化的那
/// 一段重播，不再让整行跟着一起动。
fn row_revision(spans: &[DisplaySpan]) -> u64 {
    let mut facts: Vec<(&str, u32, &str)> = spans
        .iter()
        .flat_map(|span| {
            let revision = if span.component.is_empty() {
                span.semantic_revision
            } else {
                span.component_revision
            };
            span.fact_refs
                .iter()
                .map(move |fact| (fact.as_str(), revision, span.component.as_str()))
        })
        .collect();
    facts.sort_unstable();
    facts.dedup();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if facts.is_empty() {
        for span in spans {
            hash_bytes(&mut hash, span.id.as_bytes());
            let revision = if span.component.is_empty() {
                span.semantic_revision
            } else {
                span.component_revision
            };
            hash_bytes(&mut hash, &revision.to_le_bytes());
            hash_bytes(&mut hash, span.component.as_bytes());
        }
    } else {
        for (fact, revision, component) in facts {
            hash_bytes(&mut hash, fact.as_bytes());
            hash_bytes(&mut hash, &revision.to_le_bytes());
            hash_bytes(&mut hash, component.as_bytes());
        }
    }
    hash
}

fn label_revision(label: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_bytes(&mut hash, label.as_bytes());
    hash
}

struct CardLayout {
    /// 卡头（主标题 + 可选的副标题小字，各自可能折行）。
    heading: Vec<CardText>,
    /// 每段卡头的字号。
    heading_sizes: Vec<i32>,
    /// 副标题从哪一段开始（没有副标题时等于 heading.len()）。
    heading_subtitle_start: usize,
    /// 「此前 · …」小字从哪一段开始（没有时等于 usize::MAX）。
    heading_note_start: usize,
    /// 小字和副标题之间的额外间距。
    heading_note_gap: i32,
    heading_height: i32,
    /// 每一块的段名（已编码），画在正文左侧的缩进列里。
    labels: Vec<Vec<u16>>,
    rows: Vec<CardRow>,
    padding: i32,
    gap: i32,
    line_gap: i32,
    title_size: i32,
    /// 段名的字号（不随列宽缩；放不下走马灯）。
    label_size: i32,
    /// 每块段名放不下的宽度（像素，> 0 时绘制端走马灯滚动；字号不缩）。
    label_overflow: Vec<i32>,
    /// 时间列的字号（不随宽度缩；放不下走马灯）。
    age_size: i32,
    /// 正文时间列的实际宽度（0 = 这张卡没有时间列）；测试用来核对时间桶放得下。
    #[cfg_attr(not(test), allow(dead_code))]
    age_column_width: i32,
    /// 每个块自己的段名列宽；段名只缩进本块，不让最宽的标签压缩其它区域。
    label_columns: Vec<i32>,
    footer_height: i32,
    /// 已归档卡：底部常驻「无新情报 / 即将收起」一行，高度里要预留它。
    reserve_footer: bool,
    /// 人物双列的列宽与列间距。
    columns: Option<(i32, i32)>,
}

impl CardLayout {
    fn measure(surface: &mut Surface, style: HudPanel, card: &DisplayCard) -> Self {
        let width = surface.size()[0];
        let font = style.font_size;
        // 需求 §8.1：1080p 下内边距 12、区域间距 8、行间距 4，随正文字号等比缩放。
        let padding = (font * 4 / 5).max(6).min((width / 6).max(1));
        let gap = (font * 8 / 15).max(4);
        let line_gap = (font * 4 / 15).max(2);
        let content_width = (width - 2 * padding).max(1);
        let label_size = style.prefix_size.min((content_width / 2).max(1));
        // 字号不缩：段名、时间列放不下时走马灯滚动（`CardLayout` 记下溢出量，
        // 绘制时按 `ticker_offset` 横向滚），不再把字改小，也不出「…」。
        let age_size = style.secondary_size;
        // 方案 §07.2：只有「位置 / 支援 / 追踪」这类有独立时效意义的行显示时间。
        let timed = card.heading.time.is_some()
            || card.blocks.iter().any(|block| {
                block.lines.iter().any(|line| line.time.is_some())
                    || block
                        .people
                        .iter()
                        .any(|person| person.lines.iter().any(|line| line.time.is_some()))
            });
        let age_column = move |minimum: i32| {
            if timed {
                // 预留宽度按契约常量（覆盖所有可能出现的桶文字），不随当前文字
                // 变——按当前文字预留会让每次跳桶都把整行宽度抖一下。
                // 时间文字画在 [text_right + gap, right]，可用宽度是 age_column -
                // gap，所以预留要把 gap 也加进去；上限放到内容区一半，窄卡也不至于
                // 把表格压没。
                let reserved = (f64::from(age_size) * AGE_COLUMN_EM).round() as i32 + gap;
                minimum.max(reserved).min((content_width / 2).max(1))
            } else {
                0
            }
        };
        let title_size = style.heading_size.min(content_width.max(font)).max(1);
        let subtitle_size = ((title_size * 3) / 5).max(age_size + 1).min(title_size);
        let mut heading: Vec<CardText> = Vec::new();
        let mut heading_sizes: Vec<i32> = Vec::new();
        let mut heading_subtitle_start = 0usize;
        let mut heading_note_start = usize::MAX;
        let mut heading_note_gap = 0i32;
        if !(style.paint.body.opacity == 0 || card.heading.spans.is_empty()) {
            // 「此前 · …」是事件过期后的小字提醒，单独占一行，不参与标题拆分。
            let mut note_spans: Vec<DisplaySpan> = Vec::new();
            let spans: Vec<DisplaySpan> = card
                .heading
                .spans
                .iter()
                .filter(|span| {
                    if span.id == display_model::HEADING_ARCHIVED_EVENT_ID {
                        note_spans.push((*span).clone());
                        false
                    } else {
                        true
                    }
                })
                .cloned()
                .collect();
            // 已归档卡的「重大事件 · 已归档」整句都是主标题，不拆副标题。
            let archive_only = spans
                .iter()
                .any(|span| span.id == display_model::HEADING_ARCHIVE_ONLY_ID);
            // 长标题在「 · 」处拆成主标题 + 副标题小字（例如「区域警戒」/「目标特征未知」）。
            let split = if archive_only {
                None
            } else {
                spans
                    .iter()
                    .enumerate()
                    .find_map(|(index, span)| span.text.find(" · ").map(|pos| (index, pos)))
            };
            let (title_spans, subtitle_spans): (Vec<DisplaySpan>, Vec<DisplaySpan>) = match split {
                Some((index, pos)) => {
                    let mut title = spans[..index].to_vec();
                    let mut first = spans[index].clone();
                    let rest = first.text[pos + 3..].to_owned();
                    first.text = first.text[..pos].to_owned();
                    title.push(first);
                    let mut subtitle = Vec::new();
                    if !rest.is_empty() {
                        let mut head = spans[index].clone();
                        head.text = rest;
                        subtitle.push(head);
                    }
                    subtitle.extend(spans[index + 1..].iter().cloned());
                    (title, subtitle)
                }
                None => (spans, Vec::new()),
            };
            // 右上角时间改成「更新于 X 秒前」，取整卡最近一次有效通报时间
            // （`last_effective_report_at`），而不是标题那条信号自己的时间：
            // 后来补充的载具/外貌也算一次更新。没有整卡时间时退回标题时间。
            let heading_time = card.heading.time.as_ref().map(|time| {
                let mut time = time.clone();
                if let Some(at) = card.last_effective_report_at {
                    if at.is_finite() && card.built_at.is_finite() {
                        time.reference_at = at;
                        time.kind = display_model::TimeKind::LastReport;
                        time.bucket_text = crate::police_status::lifecycle::format_age(
                            (card.built_at - at).max(0.0),
                        );
                    }
                }
                time.bucket_text = format!("更新于 {}", time.bucket_text);
                time
            });
            // 预留宽度按最长的时间桶固定（「4分40秒前」是最宽的一档），
            // 不随当前桶文字变——否则 60 秒处从「59 秒前」跳到「1分20秒前」
            // 会把标题挤得重新折行。
            // 标题右上角的时间比正文的时间桶长（「更新于 4分40秒前」）：字号不缩，
            // 放不下时同样按走马灯滚动（见 `CardText::draw` 的时间列）。
            let heading_age = if heading_time.is_some() {
                let sample = encode("更新于 4分40秒前");
                (surface.text_width(&sample, age_size, false) + gap)
                    .min((content_width / 2).max(1))
            } else {
                0
            };
            let title_rows = CardText::measure_spans_weighted(
                surface,
                &title_spans,
                heading_time.as_ref(),
                content_width,
                [title_size, age_size],
                heading_age,
                true,
                gap,
            );
            heading_sizes.extend(std::iter::repeat(title_size).take(title_rows.len()));
            heading.extend(title_rows);
            heading_subtitle_start = heading.len();
            if !subtitle_spans.is_empty() {
                let sub_rows = CardText::measure_spans_weighted(
                    surface,
                    &subtitle_spans,
                    None,
                    content_width,
                    [subtitle_size, age_size],
                    0,
                    false,
                    gap,
                );
                heading_sizes.extend(std::iter::repeat(subtitle_size).take(sub_rows.len()));
                heading.extend(sub_rows);
            }
            if !note_spans.is_empty() {
                heading_note_start = heading.len();
                heading_note_gap = (gap / 2).max(2);
                let note_rows = CardText::measure_spans_weighted(
                    surface,
                    &note_spans,
                    None,
                    content_width,
                    [subtitle_size, age_size],
                    0,
                    false,
                    gap,
                );
                heading_sizes.extend(std::iter::repeat(subtitle_size).take(note_rows.len()));
                heading.extend(note_rows);
            }
        }
        let heading_subtitle_start = heading_subtitle_start.min(heading.len());
        let heading_note_start = if heading_note_start < heading.len() {
            heading_note_start
        } else {
            usize::MAX
        };
        let heading_height =
            heading.iter().map(|part| part.height).sum::<i32>() + heading_note_gap;
        let footer_height = surface.measure(
            &encode("还有 4 条情报"),
            content_width,
            age_size,
            false,
            LEFT | SINGLE,
        );
        // 段名不再单占一行：每段按自己的段名宽度留一条缩进列（上限为内容区的
        // 一半，避免一个长段名压缩其他行的正文宽度），段名画在每段第一行的
        // 左侧，正文从列后开始折行。人物块的块名留空（人名单独一行）。
        // 字号不缩：段名比列宽时由绘制端走马灯滚动（`label_overflow`）。
        let mut labels = Vec::with_capacity(card.blocks.len());
        let mut label_columns = Vec::with_capacity(card.blocks.len());
        let mut label_overflow = Vec::with_capacity(card.blocks.len());
        let label_cap = (content_width / 2).max(1);
        for block in &card.blocks {
            let text = if style.paint.prefix.opacity == 0
                || block.label.is_empty()
                || block.kind == BlockKind::People
            {
                Vec::new()
            } else {
                encode(&block.label)
            };
            let natural = if text.is_empty() {
                0
            } else {
                surface.text_width(&text, label_size, true)
            };
            let column = if text.is_empty() {
                0
            } else {
                (natural + line_gap).min(label_cap)
            };
            let overflow = if text.is_empty() {
                0
            } else {
                (natural - (column - line_gap)).max(0)
            };
            labels.push(text);
            label_columns.push(column);
            label_overflow.push(overflow);
        }
        // 段名列统一宽度：所有块共用最宽的那一列，正文起始列一致。
        let uniform_column = label_columns.iter().copied().max().unwrap_or(0);
        for column in label_columns.iter_mut() {
            if *column > 0 {
                *column = uniform_column;
            }
        }
        // 没有时间戳的行不再预留时间列，文字不必因为空列提前折行。
        let age_for = |line: &DisplayLine| {
            if line.time.is_some() {
                age_column(font * 6)
            } else {
                0
            }
        };
        let mut rows = Vec::new();
        let mut columns = None;
        for (index, block) in card.blocks.iter().enumerate() {
            if block.kind == BlockKind::People {
                // 人数、身份等摘要行放在任何人物排版之前；以前只在通用
                // `block.lines` 分支里画，人物块被单独处理后整块摘要丢了。
                for line in &block.lines {
                    let text = CardText::measure_spans_single(
                        surface,
                        &line.spans,
                        line.time.as_ref(),
                        content_width,
                        [font, age_size],
                        age_for(line),
                        gap,
                    );
                    rows.push(CardRow {
                        block: index,
                        identity: row_identity(&line.spans),
                        line: label_revision(&line.id),
                        priority: line.priority,
                        label: false,
                        body: CardBody::Line(text),
                    });
                }
                if block.people.len() == 2 && block.layout == display_model::Layout::PeopleGrid {
                    let column_gap = gap;
                    let column_width = (content_width - column_gap) / 2;
                    if column_width >= (font * 5).max(80) {
                        let left = &block.people[0];
                        let right = &block.people[1];
                        let measure_person = |surface: &mut Surface,
                                              person: &DisplayPerson|
                         -> Vec<(CardText, u64)> {
                            person
                                .lines
                                .iter()
                                .flat_map(|line| {
                                    CardText::measure_spans(
                                        surface,
                                        &line.spans,
                                        line.time.as_ref(),
                                        column_width,
                                        [font, age_size],
                                        age_for(line),
                                        gap,
                                    )
                                    .into_iter()
                                    .map(|text| (text, row_identity(&line.spans)))
                                })
                                .collect()
                        };
                        let mut left_rows = measure_person(surface, left).into_iter();
                        let mut right_rows = measure_person(surface, right).into_iter();
                        if !left.label.trim().is_empty() || !right.label.trim().is_empty() {
                            rows.push(CardRow {
                                block: index,

                                identity: label_revision(&format!(
                                    "names/{}/{}",
                                    left.subject_id, right.subject_id
                                )),
                                line: label_revision(&format!(
                                    "names/{}/{}",
                                    left.subject_id, right.subject_id
                                )),
                                priority: 0,
                                label: false,
                                body: CardBody::Pair(
                                    Some(CardText::measure(
                                        surface,
                                        &left.label,
                                        None,
                                        column_width,
                                        [font, age_size],
                                        false,
                                        0,
                                    )),
                                    Some(CardText::measure(
                                        surface,
                                        &right.label,
                                        None,
                                        column_width,
                                        [font, age_size],
                                        false,
                                        0,
                                    )),
                                ),
                            });
                        }
                        loop {
                            let next_left = left_rows.next();
                            let next_right = right_rows.next();
                            if next_left.is_none() && next_right.is_none() {
                                break;
                            }
                            // 身份只跟两个人和这一行背后的事实有关，不跟行号有关。
                            let mut identity: u64 = 0xcbf2_9ce4_8422_2325;
                            hash_bytes(&mut identity, left.subject_id.as_bytes());
                            hash_bytes(&mut identity, right.subject_id.as_bytes());
                            if let Some((_, line)) = &next_left {
                                hash_bytes(&mut identity, &line.to_le_bytes());
                            }
                            if let Some((_, line)) = &next_right {
                                hash_bytes(&mut identity, &line.to_le_bytes());
                            }
                            rows.push(CardRow {
                                block: index,

                                identity,
                                line: identity,
                                priority: 0,
                                label: false,
                                body: CardBody::Pair(
                                    next_left.map(|(text, _)| text),
                                    next_right.map(|(text, _)| text),
                                ),
                            });
                        }
                        columns = Some((column_width, column_gap));
                        continue;
                    }
                }
                // 单列：单人、多人和放不下双列的窄屏都走这里。
                // 人名（若有）单独一行，再逐条画这个人的事实行（§08.4.4）。
                for person in &block.people {
                    // 没有名字的人不占一行（单人未具名时 `label` 是空串）。
                    if !person.label.trim().is_empty() {
                        rows.push(CardRow {
                            block: index,

                            identity: label_revision(&format!("name/{}", person.subject_id)),
                            line: label_revision(&format!("name/{}", person.subject_id)),
                            priority: 0,
                            label: false,
                            body: CardBody::Line(CardText::measure(
                                surface,
                                &person.label,
                                None,
                                content_width,
                                [font, age_size],
                                false,
                                0,
                            )),
                        });
                    }
                    for line in &person.lines {
                        let text = CardText::measure_spans_single(
                            surface,
                            &line.spans,
                            line.time.as_ref(),
                            content_width,
                            [font, age_size],
                            age_for(line),
                            gap,
                        );
                        rows.push(CardRow {
                            block: index,

                            identity: row_identity(&line.spans),
                            line: label_revision(&line.id),
                            priority: line.priority,
                            label: false,
                            body: CardBody::Line(text),
                        });
                    }
                }
                continue;
            }
            let narrow = !labels[index].is_empty();
            let label_column = label_columns[index];
            // 有段名的块：正文整块都缩进到段名列之后（首行与折行续行对齐），
            // 折行宽度也按这个宽度算。
            let block_width = if narrow {
                (content_width - label_column).max(1)
            } else {
                content_width
            };
            let mut first = true;
            for line in &block.lines {
                let text = CardText::measure_spans_single(
                    surface,
                    &line.spans,
                    line.time.as_ref(),
                    block_width,
                    [font, age_size],
                    age_for(line),
                    gap,
                );
                rows.push(CardRow {
                    block: index,

                    identity: row_identity(&line.spans),
                    line: label_revision(&line.id),
                    priority: line.priority,
                    label: first && narrow,
                    body: CardBody::Line(text),
                });
                first = false;
            }
        }
        Self {
            heading,
            heading_sizes,
            heading_subtitle_start,
            heading_note_start,
            heading_note_gap,
            heading_height,
            labels,
            label_columns,
            rows,
            padding,
            gap,
            line_gap,
            title_size,
            label_size,
            label_overflow,
            age_size,
            age_column_width: age_column(font * 6),
            footer_height,
            reserve_footer: card.is_collapsing(),
            columns,
        }
    }

    /// 这张卡有没有需要走马灯的文字（正文 / 时间列 / 段名）。
    fn has_ticker(&self) -> bool {
        self.label_overflow.iter().any(|overflow| *overflow > 0)
            || self.heading.iter().any(|part| part.age_overflow > 0)
            || self.rows.iter().any(row_has_ticker)
    }

    /// 已归档卡底部常驻一行；普通卡的 footer 只在折叠时出现。
    fn reserved_footer(&self) -> i32 {
        if self.reserve_footer {
            self.footer_height + self.gap
        } else {
            0
        }
    }

    fn rows_top(&self) -> i32 {
        let separation = if self.heading_height > 0 && !self.rows.is_empty() {
            2 * self.gap
        } else {
            0
        };
        self.padding + self.heading_height + separation
    }

    fn before_row(&self, block: usize, previous: Option<usize>) -> i32 {
        if previous == Some(block) {
            return self.line_gap;
        }
        if previous.is_some() {
            2 * self.gap
        } else {
            0
        }
    }

    fn height(&self) -> i32 {
        let mut previous = None;
        let rows = self
            .rows
            .iter()
            .map(|row| {
                let height = self.before_row(row.block, previous) + row.body.height();
                previous = Some(row.block);
                height
            })
            .sum::<i32>();
        self.rows_top() + rows + self.padding + self.reserved_footer()
    }

    /// 把视觉行按逻辑情报分组：一条情报折成几行仍然是同一条（E16）。
    fn groups(&self) -> Vec<CardGroup> {
        let mut groups: Vec<CardGroup> = Vec::new();
        let mut previous_block: Option<usize> = None;
        for (index, row) in self.rows.iter().enumerate() {
            let separator = self.before_row(row.block, previous_block);
            match groups.last_mut() {
                Some(group) if group.line == row.line => {
                    group.height += separator + row.body.height();
                    group.rows.push(index);
                }
                _ => groups.push(CardGroup {
                    line: row.line,
                    priority: row.priority,
                    rows: vec![index],
                    height: separator + row.body.height(),
                }),
            }
            previous_block = Some(row.block);
        }
        groups
    }

    /// 折叠容量：全部放得下时返回 `None`（只有一页）。
    fn folded_capacity(&self, height: i32, groups: &[CardGroup]) -> Option<i32> {
        let available = height - self.rows_top() - self.padding - self.reserved_footer();
        let total: i32 = groups.iter().map(|group| group.height.max(0)).sum();
        if total <= available {
            return None;
        }
        // 放不下时要给「还有 N 条」留一行，剩下的情报按优先级取舍。
        Some((available - self.footer_height - self.gap).max(1))
    }

    /// 所有折叠页：每页是一组组号（按版面顺序）。
    ///
    /// 第一页沿用原来的按优先级取舍；第一页放不下的组按同样的优先级排到
    /// 后面的页里，渲染端每 6 秒轮换一页，不会永远看不到。
    fn pages(&self, height: i32, groups: &[CardGroup]) -> Vec<Vec<usize>> {
        let count = groups.len();
        if count == 0 {
            return vec![Vec::new()];
        }
        let Some(capacity) = self.folded_capacity(height, groups) else {
            return vec![(0..count).collect()];
        };
        let select = |candidates: &[usize]| -> Vec<usize> {
            let logical: Vec<render_policy::LogicalLine> = candidates
                .iter()
                .map(|&group| render_policy::LogicalLine {
                    id: groups[group].line,
                    priority: groups[group].priority,
                    height: groups[group].height,
                })
                .collect();
            let mut chosen: Vec<usize> = render_policy::select_visible_lines(&logical, capacity)
                .into_iter()
                .map(|position| candidates[position])
                .collect();
            if chosen.is_empty() {
                // 单独一条比整页还高：至少给它一页，不能永远看不到。
                if let Some(&first) = candidates
                    .iter()
                    .min_by_key(|&&group| (groups[group].priority, group))
                {
                    chosen.push(first);
                }
            }
            chosen.sort_unstable();
            chosen
        };
        let mut pages = Vec::new();
        let mut rest: Vec<usize> = (0..count).collect();
        while !rest.is_empty() {
            let chosen = select(&rest);
            if chosen.is_empty() {
                break;
            }
            rest.retain(|group| !chosen.contains(group));
            pages.push(chosen);
        }
        if pages.is_empty() {
            pages.push(Vec::new());
        }
        pages
    }

    /// 第一页显示哪些视觉行，以及还有多少条情报没显示（测试用）。
    ///
    /// - 整条裁剪：一条情报要么整条显示，要么整条不显示。
    /// - 跨区域按 `priority` 取舍：后面区域里更重要的情报可以顶掉前面区域里
    ///   不那么重要的情报。
    /// - 「还有 N 条」数的是情报条数，不是折行后的视觉行数。
    #[allow(dead_code)] // 生产走 `pages` 分页；这条保留给布局测试。
    fn visible(&self, height: i32) -> (Vec<usize>, usize) {
        let groups = self.groups();
        let pages = self.pages(height, &groups);
        let rows = pages[0]
            .iter()
            .flat_map(|&group| groups[group].rows.iter().copied())
            .collect();
        let remaining = groups.len().saturating_sub(pages[0].len());
        (rows, remaining)
    }
}

/// 设置预览用的示例卡：走显示模型，不再手拼一行行字符串。
fn sample_display_card() -> DisplayCard {
    use crate::police_status::display_model::{
        BlockKind, DisplayBlock, DisplayHeading, DisplayLine, DisplayPerson, DisplaySpan,
        DisplayTime, Layout as BlockLayout, TimeKind,
    };
    use crate::police_status::lifecycle::Freshness;
    let span = |id: &str, text: &str, tone: Tone, freshness: Freshness| DisplaySpan {
        id: id.to_string(),
        fact_refs: Vec::new(),
        text: text.to_string(),
        tone,
        freshness,
        certainty: crate::police_status::fact_view::Certainty::Confirmed,
        semantic_revision: 0,
        component: String::new(),
        component_revision: 0,
        last_changed_at: 0.0,
    };
    let line = |id: &str,
                spans: Vec<DisplaySpan>,
                age: u32,
                priority: u8,
                kind: Option<TimeKind>|
     -> DisplayLine {
        DisplayLine {
            id: id.to_string(),
            spans,
            time: kind.map(|kind| DisplayTime {
                reference_at: 0.0,
                kind,
                bucket_text: crate::police_status::lifecycle::format_age(f64::from(age)),
            }),
            age: Some(age),
            priority,
        }
    };
    let scene = DisplayBlock {
        id: "scene".to_string(),
        kind: BlockKind::Scene,
        label: "现场".to_string(),
        priority: 1,
        layout: BlockLayout::Rows,
        lines: vec![
            line(
                "scene/vehicle",
                vec![span(
                    "scene/vehicle#0",
                    "深蓝色绝致刺刑官 · 向北行驶",
                    Tone::Primary,
                    Freshness::Fresh,
                )],
                12,
                1,
                None,
            ),
            line(
                "scene/location",
                vec![span(
                    "scene/location#0",
                    "目击者报告：西风群岛",
                    Tone::Primary,
                    Freshness::Fresh,
                )],
                12,
                2,
                Some(TimeKind::LastObservation),
            ),
        ],
        people: Vec::new(),
    };
    let threat = DisplayBlock {
        id: "threat".to_string(),
        kind: BlockKind::Threat,
        label: "威胁".to_string(),
        priority: 2,
        layout: BlockLayout::Rows,
        lines: vec![line(
            "threat/0",
            vec![span(
                "threat/0#0",
                "目击者报告持械",
                Tone::ThreatConfirmed,
                Freshness::Fresh,
            )],
            20,
            1,
            None,
        )],
        people: Vec::new(),
    };
    let people = DisplayBlock {
        id: "people".to_string(),
        kind: BlockKind::People,
        label: String::new(),
        priority: 3,
        layout: BlockLayout::PeopleGrid,
        lines: Vec::new(),
        people: vec![
            DisplayPerson {
                subject_id: "suspect_a".to_string(),
                label: "嫌犯 A".to_string(),
                lines: vec![
                    line(
                        "people/suspect_a/appearance",
                        vec![span(
                            "people/suspect_a/appearance#0",
                            "白人男性 · 30 多岁 · 短发",
                            Tone::Secondary,
                            Freshness::Fresh,
                        )],
                        40,
                        1,
                        None,
                    ),
                    line(
                        "people/suspect_a/clothing",
                        vec![span(
                            "people/suspect_a/clothing#0",
                            "上装 · 灰色夹克",
                            Tone::Secondary,
                            Freshness::Fresh,
                        )],
                        40,
                        2,
                        None,
                    ),
                ],
            },
            DisplayPerson {
                subject_id: "suspect_b".to_string(),
                label: "嫌犯 B".to_string(),
                lines: vec![line(
                    "people/suspect_b/appearance",
                    vec![span(
                        "people/suspect_b/appearance#0",
                        "女性 · 20 多岁 · 长发",
                        Tone::Secondary,
                        Freshness::Fresh,
                    )],
                    40,
                    1,
                    None,
                )],
            },
        ],
    };
    let support = DisplayBlock {
        id: "support".to_string(),
        kind: BlockKind::Support,
        label: "警方行动".to_string(),
        priority: 4,
        layout: BlockLayout::Rows,
        lines: vec![
            line(
                "support/0",
                vec![span(
                    "support/0#0",
                    "空中单位 · 在途",
                    Tone::Responding,
                    Freshness::Fresh,
                )],
                120,
                1,
                Some(TimeKind::LastReport),
            ),
            line(
                "support/1",
                vec![span(
                    "support/1#0",
                    "路障位置：西桥",
                    Tone::PoliceAction,
                    Freshness::Fresh,
                )],
                5,
                2,
                Some(TimeKind::LastReport),
            ),
        ],
        people: Vec::new(),
    };
    DisplayCard {
        incident_epoch: "preview".to_string(),
        heading: DisplayHeading {
            spans: vec![span(
                "heading/s0",
                "目视追捕",
                Tone::Visual,
                Freshness::Fresh,
            )],
            tone: Tone::Visual,
            time: Some(DisplayTime {
                reference_at: 0.0,
                kind: TimeKind::LastReport,
                bucket_text: "刚刚".to_string(),
            }),
        },
        blocks: vec![scene, threat, people, support],
        last_effective_report_at: Some(0.0),
        next_temporal_change_at: None,
        built_at: 0.0,
        collapse_at: None,
        fact_revision: 0,
    }
}

fn card_height(surface: &mut Surface, style: HudPanel, card: &DisplayCard) -> i32 {
    CardLayout::measure(surface, style, card).height()
}

/// 行亮度系数：3 秒内满亮，3→120 秒线性压到下限 200（约 78%）。
///
/// 纯文字卡不再靠「越旧越淡」暗示紧急度：历史情报只轻微变淡，仍保证可读
/// （需求要求历史情报保持 75%~85% 亮度），避免旧线索在余光里彻底消失。
// 警频旧行不再按年龄压暗：旧行统一走固定的灰色与亮度（OLD_ROW_ALPHA），
// 最新一条满亮。年龄只用来决定行留在屏上的时间，不参与配色。

/// 固定灰色（不看设置里的颜色），旧行统一用它。
fn gray_ink(rgb: [u8; 3], alpha: u8) -> [u8; 4] {
    [rgb[2], rgb[1], rgb[0], alpha]
}

/// 按亮度系数缩放 BGRA 的 alpha 通道，颜色保持不变。
fn scale_alpha(ink: [u8; 4], factor: u8) -> [u8; 4] {
    let alpha = (u16::from(ink[3]) * u16::from(factor) / 255) as u8;
    [ink[0], ink[1], ink[2], alpha]
}

/// 卡片退出动画时长：卡片内容消失后，保留最后一帧并整体淡出这么久。
const CARD_EXIT: Duration = Duration::from_millis(180);
/// 一条新出现/被改写的文字片段高亮多久（需求 §8.1：600～800ms）。
const CARD_HIGHLIGHT: Duration = Duration::from_millis(700);
/// 卡片内容高度变化时的过渡时长（需求 §8.3：150～220ms）。
const CARD_GROW: Duration = Duration::from_millis(190);
/// 事实被删除后，在原位淡出的时长（需求 §8 表：删除事实 → 对应文字淡出）。
const CARD_EXIT_FADE: Duration = Duration::from_millis(220);
/// 整卡首次出现时的淡入时长（需求 §8 表：首次出现 → 整卡淡入）。
const CARD_FADE_IN: Duration = Duration::from_millis(150);
/// 新增事实的文字淡入时长（需求 §8 表：新增事实 → 对应文字淡入）。
const CARD_APPEAR: Duration = Duration::from_millis(150);
/// 折叠页自动轮换的间隔：放不下的情报每 6 秒翻一页。
const CARD_ROTATE: Duration = Duration::from_secs(6);
/// 走马灯（静态卡超宽单行横向滚动）：开头停一下让人看到行首，按固定速度滚完
/// 超出的部分，再停一下让人看到行尾，然后循环（节奏与动态状态卡的 ticker 一致）。
const CARD_TICKER_PAUSE_START: f64 = 1.2;
const CARD_TICKER_PAUSE_END: f64 = 1.8;
const CARD_TICKER_SPEED: f64 = 48.0;

/// 超宽单行在 `age`（这一行首次出现的年龄）时刻的横向滚动量（像素）。
fn ticker_offset(overflow: i32, age: Duration) -> i32 {
    if overflow <= 0 {
        return 0;
    }
    let scroll = (f64::from(overflow) / CARD_TICKER_SPEED).max(0.6);
    let cycle = CARD_TICKER_PAUSE_START + scroll + CARD_TICKER_PAUSE_END;
    let t = age.as_secs_f64() % cycle;
    if t < CARD_TICKER_PAUSE_START {
        0
    } else if t < CARD_TICKER_PAUSE_START + scroll {
        let progress = (t - CARD_TICKER_PAUSE_START) / scroll;
        (f64::from(overflow) * progress).round() as i32
    } else {
        overflow
    }
}

/// 这一行当前要横向滚多少像素（不超宽、或还没到该滚的时刻都是 0）。
fn card_text_scroll(
    value: &CardText,
    motion: &std::collections::HashMap<u64, Duration>,
) -> i32 {
    if value.overflow <= 0 {
        return 0;
    }
    // 行的年龄取「最晚出现的片段」：文字一变就从头开始滚，不会半路跳。
    let age = value
        .runs
        .iter()
        .filter(|run| run.motion != 0)
        .filter_map(|run| motion.get(&run.motion).copied())
        .min()
        .unwrap_or(Duration::ZERO);
    ticker_offset(value.overflow, age)
}

/// 这一行是不是超宽、需要走马灯（用来让卡片在滚动期间持续重画）。
///
/// 正文超宽、或者时间列放不下（字号不缩，时间文字也滚）都算。
fn row_has_ticker(row: &CardRow) -> bool {
    let ticker = |value: &CardText| value.overflow > 0 || value.age_overflow > 0;
    match &row.body {
        CardBody::Line(value) => ticker(value),
        CardBody::Pair(left, right) => {
            left.as_ref().is_some_and(ticker) || right.as_ref().is_some_and(ticker)
        }
    }
}

/// 这一行片段的年龄（最早出现的片段先算），给走马灯当起始时刻用。
fn row_ticker_age(
    row: &CardRow,
    motion: &std::collections::HashMap<u64, Duration>,
) -> Duration {
    let value = match &row.body {
        CardBody::Line(value) => Some(value),
        CardBody::Pair(left, right) => left.as_ref().or(right.as_ref()),
    };
    value
        .and_then(|value| {
            value
                .runs
                .iter()
                .filter(|run| run.motion != 0)
                .filter_map(|run| motion.get(&run.motion).copied())
                .min()
        })
        .unwrap_or(Duration::ZERO)
}

/// 卡片底部右侧的动态提示：折叠页轮换倒计时 / 自动收起倒计时。
#[derive(Clone, Copy, Debug, Default)]
struct CardFooter {
    /// 距离下一页还有几秒（只有多页时有值）。
    rotate_in: Option<u32>,
    /// 自动收起卡（「已归档」/结束摘要）距离收起还有几秒。
    collapse_in: Option<u32>,
}

/// 退出动画的亮度系数：180ms 内从满亮平滑降到 0。
fn exit_dim(elapsed: Duration) -> u8 {
    ui_motion::alpha(ui_motion::fade_out(
        elapsed.as_secs_f32() / CARD_EXIT.as_secs_f32(),
    ))
}

fn draw_card(
    surface: &mut Surface,
    style: HudPanel,
    card: &DisplayCard,
    elapsed: Duration,
    review_window: Duration,
    page: usize,
    footer: CardFooter,
    motion: &std::collections::HashMap<u64, Duration>,
    now: Instant,
    fade_in: u8,
    ghosts: &[(String, i32, Instant)],
    folded_rows: &mut Vec<u64>,
    out_rows: &mut Vec<(u64, String, i32)>,
) -> usize {
    draw_card_dim(
        surface,
        style,
        card,
        elapsed,
        review_window,
        255,
        page,
        footer,
        motion,
        now,
        fade_in,
        ghosts,
        folded_rows,
        out_rows,
    )
}

/// 画卡片；`dim` 是整体亮度上限（255 为满亮），退出动画用它整体淡出。
fn draw_card_dim(
    surface: &mut Surface,
    style: HudPanel,
    card: &DisplayCard,
    _elapsed: Duration,
    _review_window: Duration,
    dim: u8,
    page: usize,
    footer_info: CardFooter,
    motion: &std::collections::HashMap<u64, Duration>,
    now: Instant,
    fade_in: u8,
    ghosts: &[(String, i32, Instant)],
    folded_rows: &mut Vec<u64>,
    out_rows: &mut Vec<(u64, String, i32)>,
) -> usize {
    let dim = (u16::from(dim) * u16::from(fade_in) / 255) as u8;
    let [width, height] = surface.size();
    let layout = CardLayout::measure(surface, style, card);
    let padding = layout.padding;
    let right = width - padding;
    let bottom = layout.height().min(height);
    let groups = layout.groups();
    let pages = layout.pages(bottom, &groups);
    let page = page % pages.len().max(1);
    let visible_rows: Vec<usize> = pages[page]
        .iter()
        .flat_map(|&group| groups[group].rows.iter().copied())
        .collect();
    let remaining = groups.len().saturating_sub(pages[page].len());
    let collapsing = card.is_collapsing();
    // 颜色只由片段语气决定（方案 §08.2），不再按中文关键词猜危险（D10）。
    let ink = |tone: Tone| {
        scale_alpha(
            style
                .paint
                .body
                .police_ink(display_model::tone_rgb(tone), 255),
            dim,
        )
    };
    // 标题下的细线：左端用语气色，向右渐隐。
    let separator_rgb = if card.heading.tone == Tone::Search {
        display_model::SEPARATOR_SEARCH_RGB
    } else {
        display_model::SEPARATOR_RGB
    };
    let separator_alpha = 90;
    // 直角细框淡黑底 + 四角框标（左上角随语气色）。
    let background = scale_alpha(
        style.paint.prefix.police_ink(display_model::BACKGROUND_RGB, 166),
        dim,
    );
    surface.fill([0, 0, width, bottom], background);
    let mark_rgb: [u8; 3] = match card.heading.tone {
        Tone::Visual | Tone::Responding | Tone::ThreatConfirmed => [74, 138, 255],
        Tone::Search | Tone::ThreatPossible => [106, 191, 240],
        Tone::Historical | Tone::Ended => [212, 180, 143],
        _ => [176, 164, 154],
    };
    let mark = scale_alpha([mark_rgb[0], mark_rgb[1], mark_rgb[2], 230], dim);
    let quiet = scale_alpha([200, 205, 210, 120], dim);
    let arm = (style.font_size / 2).clamp(8, 16).min((width / 8).max(4));
    let thick = (style.font_size / 14).clamp(1, 2);
    let b = bottom.max(thick);
    surface.fill([0, 0, arm, thick], mark);
    surface.fill([0, 0, thick, arm], mark);
    surface.fill([width - arm, 0, width, thick], quiet);
    surface.fill([width - thick, 0, width, arm], quiet);
    surface.fill([0, b - thick, arm, b], quiet);
    surface.fill([0, b - arm, thick, b], quiet);
    surface.fill([width - arm, b - thick, width, b], quiet);
    surface.fill([width - thick, b - arm, width, b], quiet);

    let title_end = (padding + layout.heading_height).min(bottom);
    let mut title_top = padding;
    let mut heading_index = 0usize;
    // 标题跟随语气色（追捕暖橙 / 警戒琥珀 / 历史灰蓝 / 结束灰）。
    let heading_rgb = |tone: Tone| match tone {
        Tone::Visual | Tone::Responding => [255, 155, 100],
        Tone::Search | Tone::ThreatPossible => [240, 191, 106],
        Tone::Historical | Tone::Ended => [190, 204, 220],
        Tone::ThreatConfirmed => [255, 139, 133],
        other => display_model::tone_rgb(other),
    };
    let heading_ink = |tone: Tone| {
        scale_alpha(
            style.paint.body.police_ink(heading_rgb(tone), 255),
            dim,
        )
    };
    for part in &layout.heading {
        if heading_index == layout.heading_note_start {
            title_top += layout.heading_note_gap;
        }
        let end = (title_top + part.height).min(title_end);
        let size = layout
            .heading_sizes
            .get(heading_index)
            .copied()
            .unwrap_or(layout.title_size);
        let bold = heading_index < layout.heading_subtitle_start;
        part.draw(
            surface,
            [padding, title_top, right, end],
            [size, layout.age_size],
            bold,
            &heading_ink,
            layout.gap,
            motion,
            0,
        );
        heading_index += 1;
        title_top = end;
    }
    if layout.heading_height > 0 && !layout.rows.is_empty() {
        let y = (title_end + layout.gap).min(bottom - 1);
        surface.fill(
            [padding, y, right, y + 1],
            scale_alpha(
                style.paint.body.police_ink(separator_rgb, separator_alpha),
                dim,
            ),
        );
    }
    let footer = if remaining > 0 || collapsing || footer_info.rotate_in.is_some() {
        layout.footer_height + layout.gap
    } else {
        0
    };
    let limit = bottom - padding - footer;
    if crate::trace::is_debug() {
        let visible_ids: Vec<u64> = visible_rows
            .iter()
            .map(|&index| layout.rows[index].identity)
            .collect();
        let folded_ids: Vec<u64> = layout
            .rows
            .iter()
            .enumerate()
            .filter(|(index, _)| !visible_rows.contains(index))
            .map(|(_, row)| row.identity)
            .collect();
        crate::trace::debug(
            "card.layout",
            serde_json::json!({
                "channel": "police",
                "built_at": card.built_at,
                "viewport": [width, height],
                "layout_height": layout.height(),
                "bottom": bottom,
                "limit": limit,
                "logical_rows": layout.rows.len(),
                "selected_ids": visible_ids,
                "folded_ids": folded_ids,
                "folded_count": remaining,
            }),
        );
    }
    let mut top = layout.rows_top();
    let mut previous: Option<usize> = None;
    let chosen: Vec<bool> = {
        let mut flags = vec![false; layout.rows.len()];
        for &index in &visible_rows {
            if let Some(slot) = flags.get_mut(index) {
                *slot = true;
            }
        }
        flags
    };
    // 一条逻辑情报要么整条放得下，要么整条折叠：先按真实分隔线与高度计算
    // 每组的落点，超出 limit 的组整组不画（issue 04），并记入 folded_rows
    // 以便不生成删除幽灵行（issue 07）。
    let mut scheduled: Vec<(usize, i32, i32)> = Vec::new();
    let mut dropped_lines = 0usize;
    for group in &groups {
        let selected = group
            .rows
            .iter()
            .any(|&index| chosen.get(index).copied().unwrap_or(false));
        if !selected {
            // 不在这一页的组也是折叠，不是被删除的事实，不生成幽灵行。
            for &index in &group.rows {
                folded_rows.push(layout.rows[index].identity);
            }
            continue;
        }
        let mut trial_top = top;
        let mut trial_previous = previous;
        let mut positions = Vec::with_capacity(group.rows.len());
        let mut fits = true;
        for &index in &group.rows {
            let row = &layout.rows[index];
            trial_top += layout.before_row(row.block, trial_previous);
            let end = trial_top + row.body.height();
            if end > limit {
                fits = false;
                break;
            }
            positions.push((index, trial_top, end));
            // 下一行/下一组从这一行的底边继续，不能停在行首，否则后续行会叠上来。
            trial_top = end;
            trial_previous = Some(row.block);
        }
        if fits {
            scheduled.extend(positions);
            top = trial_top;
            previous = trial_previous;
        } else {
            dropped_lines += 1;
            for &index in &group.rows {
                folded_rows.push(layout.rows[index].identity);
            }
        }
    }
    let remaining = remaining + dropped_lines;
    // 真正画出来（整条完整落入 limit）的行边界：幽灵行不得盖住这些有效文字。
    let mut drawn_rects: Vec<(i32, i32)> = Vec::new();
    for &(index, top, end) in &scheduled {
        let row = &layout.rows[index];
        let text = row_text(row);
        // 快照记的是"这一行的身份"，不是行号：下一帧拿它判断哪一行真的
        // 消失了，消失的才安排淡出（方案 V4 §04.3 / E02）。必须等分隔线与
        // 高度检查之后才记：没画出来的行不是已上屏内容，y 也要用实际绘制
        // 起点（加完 block separator 之后），否则幽灵行会落在错误高度。
        if !text.is_empty()
            && !out_rows
                .iter()
                .any(|(identity, _, _)| *identity == row.identity)
        {
            out_rows.push((row.identity, text, top));
        }
        drawn_rects.push((top, end));
        // 整个块都缩进到段名列之后（不只是带段名的那一行），折行续行才和首行对齐。
        let offset = layout.label_columns[row.block];
        if row.label {
            // 段名画在缩进列里：基线跟着正文首行走，高度给足，别把下半截切掉。
            // 字号不缩：段名比列宽（列宽被上限压住）时在列内走马灯滚动。
            let label_size = layout.label_size;
            let label_top = top + (style.font_size - label_size).max(0) * 88 / 100;
            let label_bottom = (label_top + label_size * 5 / 4).min(end);
            let column_right = padding + offset - layout.line_gap;
            let overflow = layout.label_overflow[row.block];
            let scroll = if overflow > 0 {
                ticker_offset(overflow, row_ticker_age(row, motion))
            } else {
                0
            };
            let label_width = (column_right - padding) + overflow;
            surface.with_text_clip_rect([padding, label_top, column_right, label_bottom], |surface| {
                surface.text(
                    &layout.labels[row.block],
                    [
                        padding - scroll,
                        label_top,
                        padding - scroll + label_width + 2,
                        label_bottom,
                    ],
                    label_size,
                    true,
                    LEFT | SINGLE | NO_TRIM,
                    ink(Tone::Secondary),
                );
            });
        }
        // 新增事实：对应文字 150ms 淡入；刚变化的片段 700ms 亮一档（§09.2）。
        // 不再按整行年龄压暗（D19）：稳定事实一直保持可读，历史事实改用
        // Historical 语气色区分，而不是把线索在余光里渐渐抹掉。
        // §04.2 / E13：淡入与高亮按片段算（在 `CardText::draw` 里按每个片段的
        // 动画键取），行这一层只负责整体明暗。
        let row_ink = |tone: Tone| {
            scale_alpha(
                style
                    .paint
                    .body
                    .police_ink(display_model::tone_rgb(tone), 255),
                dim,
            )
        };
        match &row.body {
            CardBody::Line(value) => value.draw(
                surface,
                [padding + offset, top, right, end],
                [style.font_size, layout.age_size],
                false,
                &row_ink,
                layout.gap,
                motion,
                card_text_scroll(value, motion),
            ),
            CardBody::Pair(left, right_part) => {
                if let Some((column, column_gap)) = layout.columns {
                    if let Some(left) = left {
                        left.draw(
                            surface,
                            [padding + offset, top, padding + offset + column, end],
                            [style.font_size, layout.age_size],
                            false,
                            &row_ink,
                            layout.gap,
                            motion,
                            card_text_scroll(left, motion),
                        );
                    }
                    if let Some(right_part) = right_part {
                        right_part.draw(
                            surface,
                            [padding + offset + column + column_gap, top, right, end],
                            [style.font_size, layout.age_size],
                            false,
                            &row_ink,
                            layout.gap,
                            motion,
                            card_text_scroll(right_part, motion),
                        );
                    }
                }
            }
        }
    }
    // 需求 §7.7：被删除的事实在原位淡出，而不是瞬间消失。
    for (text, y, since) in ghosts {
        if *y >= limit {
            continue;
        }
        // 幽灵行（被删掉的旧事实）也要按实测行高给足高度，不能拿字号当行高，
        // 否则淡出时文字下半截会被裁掉一截。
        let encoded = encode(text);
        let ghost_height = surface
            .measure(
                &encoded,
                (right - padding).max(1),
                style.font_size,
                false,
                LEFT | SINGLE,
            )
            .max(1);
        // 布局变化后旧 y 可能已经压在新行上：那一行现在是有效文字，幽灵
        // 不能被画到它上面去（否则会出现叠字/残影）。
        if drawn_rects
            .iter()
            .any(|(top, end)| *y < *end && *top < (*y + ghost_height).min(limit))
        {
            continue;
        }
        let age = now.saturating_duration_since(*since);
        if age >= CARD_EXIT_FADE {
            continue;
        }
        let alpha = ui_motion::alpha(ui_motion::fade_out(
            age.as_secs_f32() / CARD_EXIT_FADE.as_secs_f32(),
        ));
        // 幽灵行按文字自己的宽度给盒子：DirectWrite 只在盒子比文字窄时才把尾巴
        // 换成「…」，这里不缩盒子（画布右缘会把它裁掉，不会出现省略号）。
        let ghost_width = surface.text_width(&encoded, style.font_size, false);
        surface.text(
            &encoded,
            [
                padding,
                *y,
                padding + ghost_width,
                (*y + ghost_height).min(limit),
            ],
            style.font_size,
            false,
            LEFT | SINGLE | NO_TRIM,
            scale_alpha(ink(Tone::Primary), alpha),
        );
    }
    if footer > 0 {
        let footer_bounds = [padding, limit + layout.gap, right, bottom - padding];
        if collapsing {
            // 已归档事件 / 结束摘要：说清楚「没有新情报了，马上收起」。
            surface.text(
                &encode("无新情报"),
                footer_bounds,
                style.secondary_size,
                false,
                LEFT | SINGLE | NO_TRIM,
                ink(Tone::Secondary),
            );
            if let Some(secs) = footer_info.collapse_in {
                surface.text(
                    &encode(&format!("即将收起 · {secs}s")),
                    footer_bounds,
                    style.secondary_size,
                    false,
                    RIGHT | SINGLE | NO_TRIM,
                    ink(Tone::Secondary),
                );
            }
        } else {
            // 高度不够时把剩下的情报折叠成一句「还有 N 条」，绝不静默丢弃。
            // N 是没显示的情报条数，不是折行后的视觉行数（方案 V4 §04.3 / E16）。
            // 多页时前面标出当前页，免得「还有 N 条」被理解成整张卡只剩 N 条。
            let left_text = if pages.len() > 1 {
                format!(
                    "第 {}/{} 页 · 还有 {remaining} 条情报",
                    page + 1,
                    pages.len()
                )
            } else {
                format!("还有 {remaining} 条情报")
            };
            let left_encoded = encode(&left_text);
            // 页脚按文字自己的宽度给盒子：窄卡上也不会被换成「还有 N 条…」。
            let left_width = surface.text_width(&left_encoded, style.secondary_size, false);
            surface.text(
                &left_encoded,
                [
                    padding,
                    footer_bounds[1],
                    padding + left_width,
                    footer_bounds[3],
                ],
                style.secondary_size,
                false,
                LEFT | SINGLE | NO_TRIM,
                ink(Tone::Secondary),
            );
            if let Some(secs) = footer_info.rotate_in {
                // 右侧：页码点 + 「N 秒后轮换」，每 6 秒换到下一页。
                let label = encode(&format!("{secs} 秒后轮换"));
                let label_width = surface.text_width(&label, style.secondary_size, false);
                surface.text(
                    &label,
                    footer_bounds,
                    style.secondary_size,
                    false,
                    RIGHT | SINGLE | NO_TRIM,
                    ink(Tone::Secondary),
                );
                let dot = (style.secondary_size / 3).max(3);
                let spacing = (dot / 2).max(2);
                let (first, last) = if pages.len() <= 8 {
                    (0, pages.len())
                } else {
                    let first = page.saturating_sub(3).min(pages.len() - 8);
                    (first, first + 8)
                };
                let mut x = right - label_width - layout.gap - dot;
                let top = limit + layout.gap;
                let mid = (top + bottom - padding) / 2;
                let dot_top = (mid - dot / 2).max(top);
                for index in (first..last).rev() {
                    let color = if index == page {
                        heading_ink(Tone::Visual)
                    } else {
                        scale_alpha(ink(Tone::Secondary), 120)
                    };
                    surface.fill([x, dot_top, x + dot, (dot_top + dot).min(bottom - padding)], color);
                    x -= dot + spacing;
                }
            }
        }
    }
    pages.len()
}

/// Renders the layout editor's sample content with the same painter as the HUD.
#[derive(Default)]
pub struct PreviewPainter {
    panels: [Option<PreviewFrame>; Module::ALL.len()],
    /// 拖动进行中：重排按 `RELAYOUT_INTERVAL` 节流。
    ///
    /// 改高度、改缩放、改换行宽度时文字确实要变，但每个鼠标事件都重排一次
    /// （DirectWrite 排版 + 重新建位图）会把拖动卡成幻灯片。节流期间沿用
    /// 上一帧：画面与「可显示 N 行」读数都出自这一帧，两边始终一致。
    throttled: bool,
    /// 有必须重排的改动（松手、刷新）：下一次绘制一定要重排。
    pending: bool,
    /// 上一次真正重排的时刻（节流用）。
    last_relayout: Option<Instant>,
}

/// 拖动过程中两次重排之间的最小间隔：每秒 20 次，拖动跟手，文字也不会重排到卡。
const RELAYOUT_INTERVAL: Duration = Duration::from_millis(50);

struct PreviewFrame {
    surface: Surface,
    key: PreviewKey,
    /// 这一帧实际画出来的文字行数（警情卡不按行排，为 `None`）。
    lines: Option<i32>,
}

/// 预览帧的缓存键：只收**会改变画面内容**的东西。
///
/// 位置不在键里：位置只决定「画到画布的哪里」，与这一帧画什么无关。
/// 键里带了位置的话，每拖动一下都要重排一次文字，拖动直接卡住。
#[derive(Clone, Debug, PartialEq)]
struct PreviewKey {
    /// 预览画布尺寸（画布像素）。
    size: [i32; 2],
    /// 面板内容：字号、行距、留白、颜色……
    panel: PanelContent,
    /// 这块区域的样式指纹：字体族、显示模式、警情与警频的全局外观……
    styles: ModuleStyleKey,
}

/// 算某个模块这一帧的缓存键。
fn preview_key(
    module: Module,
    size: [i32; 2],
    panel: &HudPanel,
    settings: &Settings,
    layout: Option<&HudLayout>,
) -> PreviewKey {
    PreviewKey {
        size,
        panel: panel.content(),
        styles: settings.module_style_key(module, layout),
    }
}

impl PreviewPainter {
    pub fn clear(&mut self) {
        self.panels = Default::default();
        self.pending = true;
    }

    /// 拖动开始：接下来的重排按 `RELAYOUT_INTERVAL` 节流。
    pub fn begin_drag(&mut self) {
        self.throttled = true;
    }

    /// 拖动结束：下一次绘制一定要重排到最终状态（松手时的那一帧）。
    pub fn end_drag(&mut self) {
        self.throttled = false;
        self.pending = true;
    }

    /// 现在能不能重排：不在拖动中，或者有必须重排的改动，或者距上次重排够久了。
    fn may_relayout(&self) -> bool {
        if self.pending || !self.throttled {
            return true;
        }
        self.last_relayout
            .is_none_or(|last| last.elapsed() >= RELAYOUT_INTERVAL)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        target: HDC,
        module: Module,
        [x, y, width, height]: [i32; 4],
        panel: HudPanel,
        settings: &Settings,
        layout: Option<&HudLayout>,
        preview_scale: f32,
    ) {
        let (preview_scale, lyrics_mode) = panel
            .preview_geometry()
            .map(|(_, scale, mode)| (scale, mode))
            .unwrap_or_else(|| (preview_scale, settings.subtitle_styles.lyrics_mode(layout)));
        if self
            .ensure_frame(
                module,
                [width, height],
                panel,
                settings,
                layout,
                preview_scale,
                lyrics_mode,
            )
            .is_none()
        {
            return;
        }
        let Some(index) = Module::ALL.iter().position(|&current| current == module) else {
            return;
        };
        if let Some(frame) = &self.panels[index] {
            // 节流期间沿用的是上一帧，尺寸可能和现在的框不同：只画进框里，
            // 免得旧内容溢出到框外（框缩小时按游戏的口径裁掉，多出来的地方
            // 本来也放不下）。
            let [frame_width, frame_height] = frame.surface.size();
            frame.surface.blit_part(
                target,
                x,
                y,
                width.min(frame_width),
                height.min(frame_height),
            );
        }
    }

    /// 准备（必要时重画）某个模块的预览画布；读数和绘制共用同一帧。
    fn ensure_frame(
        &mut self,
        module: Module,
        [width, height]: [i32; 2],
        mut panel: HudPanel,
        settings: &Settings,
        layout: Option<&HudLayout>,
        preview_scale: f32,
        lyrics_mode: crate::settings::LyricsMode,
    ) -> Option<()> {
        if width < 1 || height < 1 {
            return None;
        }
        let index = Module::ALL.iter().position(|&current| current == module)?;
        let key = preview_key(module, [width, height], &panel, settings, layout);
        let stale = self.panels[index]
            .as_ref()
            .is_none_or(|frame| frame.key != key);
        if stale {
            // 节流只挡「更新」：还没画过这一帧的模块立刻画，别让预览空着。
            if self.panels[index].is_some() && !self.may_relayout() {
                // 节流窗口内：沿用上一帧。画面与读数都出自这一帧，两边一致。
                return Some(());
            }
            let Ok(mut surface) = Surface::new(width, height) else {
                return None;
            };
            // 缩放口径：经典字幕的字号已经是「视口像素」（`HudPanel::place` 按视口
            // 缩放过了），所以按「框画布高 / 框视口高」缩一次就是「视口像素 →
            // 预览像素」；上游内容排版在 1920×1080 设计像素里，比例是
            // `preview_scale`（「设计像素 → 预览像素」，与真实 HUD 同一口径）。
            // 两者换算到同一处：设计像素 × preview_scale，于是同一页里各模块的
            // 「字相对框有多大」一致。
            //
            // 同时记下缩放前的字号、带高与缩放比例：`caption_layout` 里带绝对
            // 像素下限的阈值（如 6/9/12、留白 4/3）按这个比例换算，缩略图和游戏
            // 同一框高才会判定出相同的行数。
            let design_band_height = panel.bounds[3].max(1);
            let design_font_size = panel.font_size.max(1);
            let ratio = f64::from(height) / f64::from(design_band_height);
            let scale = |size| (f64::from(size) * ratio).round() as i32;
            panel.font_size = scale(panel.font_size).max(1);
            panel.prefix_size = scale(panel.prefix_size).max(1);
            panel.secondary_size = scale(panel.secondary_size).max(1);
            panel.heading_size = scale(panel.heading_size).max(1);
            panel.letter_spacing = scale(panel.letter_spacing);
            panel.top_inset = panel.top_inset.map(scale);
            panel.preview_scale_permille = (ratio * 1000.0).round().clamp(1.0, 1_000_000.0) as i32;
            panel.design_font_size = design_font_size;
            panel.design_band_height = design_band_height;
            panel.set_preview_height(height);
            surface.set_font_family(settings.subtitle_styles.blocks.get(module).font_family());
            surface.set_letter_spacing(panel.letter_spacing);
            let lines = draw_sample(
                &mut surface,
                panel,
                module,
                settings,
                lyrics_mode,
                preview_scale,
            );
            self.panels[index] = Some(PreviewFrame {
                surface,
                key,
                lines,
            });
            self.last_relayout = Some(Instant::now());
            self.pending = false;
        }
        Some(())
    }

    /// 位置预览用：这块区域按当前设置实际画出几行字幕。
    ///
    /// 读数直接取自预览画面这一帧的实际排版结果（消息块、折行、副行与歌词行都
    /// 走与游戏相同的 `caption_layout` 口径），因此「可显示 N 行」必然等于预览
    /// 画面实际画出的行数，也与同样框高下游戏会显示的行数同口径。
    ///
    /// 警情卡不是按行排版的（标题 + 结构化条目），返回 `None`，调用方按
    /// 「不适用」显示。
    pub fn caption_lines(
        &mut self,
        module: Module,
        panel: &HudPanel,
        settings: &Settings,
        layout: Option<&HudLayout>,
    ) -> Option<i32> {
        if module == Module::PoliceStatus {
            return None;
        }
        let (box_size, preview_scale, lyrics_mode) = panel.preview_geometry()?;
        self.ensure_frame(
            module,
            box_size,
            *panel,
            settings,
            layout,
            preview_scale,
            lyrics_mode,
        )?;
        let index = Module::ALL.iter().position(|&current| current == module)?;
        self.panels[index].as_ref().and_then(|frame| frame.lines)
    }
}

fn upstream_status_look(settings: &Settings) -> upstream::UpstreamLook {
    let block = &settings.subtitle_styles.blocks.police_status;
    let body = block.text_size.map_or(18.0, |size| size.max(1) as f32);
    let heading = block
        .heading_text_size
        .map_or((body * 20.0 / 18.0).round(), |size| size.max(1) as f32);
    let prefix = block
        .paint
        .prefix_size
        .map_or((body * 17.0 / 18.0).round(), |size| size.max(1) as f32);
    let secondary = block
        .secondary_text_size
        .map_or((body * 15.0 / 18.0).round(), |size| size.max(1) as f32);
    upstream::UpstreamLook {
        headline: heading,
        heading: prefix,
        body,
        support: secondary,
        meta: secondary,
        age: secondary,
        prefix_color: block.paint.prefix.color,
        prefix_opacity: f32::from(block.paint.prefix.opacity) / 100.0,
        body_color: block.paint.body.color,
        body_opacity: f32::from(block.paint.body.opacity) / 100.0,
        ..upstream::UpstreamLook::default()
    }
}

fn upstream_radio_look(settings: &Settings) -> upstream::UpstreamLook {
    let block = &settings.subtitle_styles.blocks.police_radio;
    let body = block.text_size.map_or(24.0, |size| size.max(1) as f32);
    let label = block
        .paint
        .prefix_size
        .map_or(body, |size| size.max(1) as f32);
    let source = block
        .secondary_text_size
        .map_or((body * 19.0 / 24.0).round(), |size| size.max(1) as f32);
    upstream::UpstreamLook {
        caption: body,
        label,
        source,
        prefix_color: block.paint.prefix.color,
        prefix_opacity: f32::from(block.paint.prefix.opacity) / 100.0,
        body_color: block.paint.body.color,
        body_opacity: f32::from(block.paint.body.opacity) / 100.0,
        ..upstream::UpstreamLook::default()
    }
}

/// 预览用的示例文本（译文, 原文）：绘制与「可显示 N 行」读数共用同一份，
/// 免得读数按的示例和画出来的不一样。
///
/// 电台与播客是一段连贯的夜话（路况播报 + 播客穿插），NPC 是一段问路对话，
/// 都是一段连续、自洽的聊天；长句在默认宽度下会折成两行，框拉高时能一直填到
/// 游戏上限（`MAX_HISTORY = 8` 条旧句 + 当前句，单块最多 2 行）。
struct DialogueSample {
    translation: &'static str,
    original: &'static str,
    /// true = 播客前缀「播客：」，false = 电台前缀「电台：」。
    podcast: bool,
}

const SAMPLE_DIALOGUE: (&str, &str) = (
    "滨海路车多，出发前记得看看路况。",
    "Check traffic before taking the coast road.",
);

/// 时间顺序从早到晚排列（末尾最新）；绘制时倒过来取最近的 8 条作历史句。
const SAMPLE_DIALOGUE_HISTORY: &[DialogueSample] = &[
    DialogueSample {
        translation: "各位晚上好，欢迎收听今晚的《城市夜谈》，我是主持人小周，节目开始前先看看听众发来的路况留言。",
        original: "Good evening, welcome to tonight's City Talk, I'm your host Xiao Zhou, and before we begin let's check the traffic messages from our listeners.",
        podcast: true,
    },
    DialogueSample {
        translation: "临时路况提醒：港口东侧路段从今晚十点开始封闭施工，预计持续到明天清晨六点，请过往车辆提前绕行。",
        original: "Traffic advisory: the east port road closes at ten tonight for construction until six tomorrow morning, please detour in advance.",
        podcast: false,
    },
    DialogueSample {
        translation: "有听众说封路以后从市中心去码头要绕到北边立交桥，比平时多花二十来分钟，导航还没更新这条消息。",
        original: "A listener says getting to the port from downtown now means looping by the north overpass, roughly twenty minutes slower, and the navigation apps have not updated yet.",
        podcast: true,
    },
    DialogueSample {
        translation: "施工方表示今晚会加派人员在主要路口疏导，沿线也摆好了临时指示牌，请大家按照现场指挥依次通过。",
        original: "The contractor says extra staff will direct traffic at the main junctions tonight and temporary signs are in place, so please follow on-site directions.",
        podcast: false,
    },
    DialogueSample {
        translation: "我们刚刚联系上一位出租车司机，他说从老城区出来以后一路都在排队，尤其是靠近港区入口那一段车流几乎没动过，建议大家今晚尽量别往码头方向挤。",
        original: "We just reached a taxi driver who says traffic has been backed up all the way from the old town, especially near the port entrance where it barely moves, so he advises avoiding the docks tonight.",
        podcast: true,
    },
    DialogueSample {
        translation: "收到现场反馈：滨海路东段由西向东方向车流明显增多，几个信号灯路口已经排起长队，准备去港口的司机请提前从北岸大道绕行。",
        original: "Feedback from the scene: eastbound traffic on the coast road has grown noticeably and several signalized junctions are backed up, so drivers heading to the port should take the north shore road instead.",
        podcast: false,
    },
    DialogueSample {
        translation: "说到绕行路线，有住在海边的听众提醒，北岸大道晚上路灯比较暗，靠近堤岸那一段还有横风，骑车和开小车的朋友经过时一定要放慢速度、把车灯打开。",
        original: "Speaking of detours, a listener living by the sea warns that the north shore road is dimly lit at night and crosswinds hit near the seawall, so cyclists and small cars should slow down and turn their lights on.",
        podcast: true,
    },
    DialogueSample {
        translation: "另外提醒各位：老码头出口附近今晚潮水上涨，最外侧车道已经临时封闭，现场摆了反光锥桶，经过的时候请减速慢行并注意避让施工人员。",
        original: "Also a reminder: the tide has risen near the old dock exit tonight and the outermost lane is temporarily closed, with reflective cones in place, so slow down and watch for construction workers when passing.",
        podcast: false,
    },
    DialogueSample {
        translation: "节目组收到一段语音留言，一位在码头附近工作的听众说，他们今晚要赶在封路前把最后一批货装完，希望路过的车辆能多给大货车留一点转弯的空间。",
        original: "We received a voice message from a listener working near the docks who says they must finish loading the last shipment before the closure, and hopes passing cars will give the trucks more room to turn.",
        podcast: true,
    },
    DialogueSample {
        translation: "刚刚接到更新：滨海路与灯塔街交叉口发生一起轻微剐蹭，车辆正在等待拖车，现场只剩一条车道可通行，请后方来车耐心排队不要占用应急通道。",
        original: "An update just came in: a minor sideswipe at the coast road and Lighthouse Street junction has vehicles waiting for a tow truck and only one lane open, so please queue patiently and keep the emergency lane clear.",
        podcast: false,
    },
    DialogueSample {
        translation: "还有听众问夜里隧道安不安全，交警说灯光偏暗但通行正常，骑车经过记得开灯。",
        original: "A listener asked about the tunnel at night; police say it is dim but open, so cyclists should use lights.",
        podcast: false,
    },
    DialogueSample {
        translation: "施工方补充说，如果今晚天气允许，他们会尽量提前一小时拆除围挡，请留意最新路况播报。",
        original: "The contractor may remove the barriers an hour early if weather holds, so watch the latest traffic report.",
        podcast: true,
    },
];

const SAMPLE_NPC: (&str, &str) = (
    "便利店就在前面那个路口。",
    "The store is at the next corner.",
);

/// 时间顺序从早到晚排列（末尾最新）；绘制时倒过来取最近的 8 条作历史句。
const SAMPLE_NPC_HISTORY: &[(&str, &str)] = &[
    (
        "请问附近还有开着的便利店吗？我绕了两圈都没找到。",
        "Excuse me, is there a convenience store still open nearby? I have been around twice and could not find one.",
    ),
    (
        "前面那条街拐角原来有一家，不知道这么晚还营不营业。",
        "There used to be one on the corner of the next street, I am not sure whether it is still open this late.",
    ),
    (
        "我刚从那边过来，灯还亮着，门口停了一辆送货车。",
        "I just came from there, the lights are still on and a delivery van is parked outside.",
    ),
    (
        "那太好了，我手机快没电了，想进去买根充电线。",
        "That is great, my phone is almost out of battery and I want to buy a charging cable there.",
    ),
    (
        "你顺着这条路一直往前走，看到第二个红绿灯别过马路，右手边那栋旧楼底层就是那家便利店，招牌有点小，晚上很容易被路边的树挡住。",
        "Keep walking straight down this road, at the second traffic light do not cross, and the convenience store is on the ground floor of the old building on your right; the sign is small and easily hidden by the trees at night.",
    ),
    (
        "如果走到前面那个加油站还没看见，就说明你走过头了，往回退半条街，在修车铺旁边有个小铁门，从那个门进去就是便利店的后门。",
        "If you reach the gas station ahead and still do not see it, you have gone too far; back up half a block, there is a small iron gate beside the repair shop and that gate leads to the store's back door.",
    ),
    (
        "对了，那家店门口最近在修人行道，砖头堆得有点乱，你过去的时候注意脚下，别踩到那些松动的路沿石，晚上也没有路灯照着。",
        "By the way, they are repairing the sidewalk in front of the store and the bricks are piled a bit messily, so watch your step and avoid the loose curb stones, there is no streetlight there at night.",
    ),
    (
        "他们收银台旁边还有一台自助热水机，夜里跑车的司机都爱去那儿接热水，不过杯子要自己带，店里卖的那种纸杯经常一到半夜就断货。",
        "There is a self-service hot water machine next to the counter and night drivers love to stop there for hot water, but bring your own cup because the paper cups they sell often run out around midnight.",
    ),
    (
        "我上次去买东西的时候，店员说他们一般凌晨两点才关门，要是你去得晚，可以先看看卷帘门是不是拉下来了一半，别以为已经打烊了。",
        "When I shopped there last time the clerk said they usually close around two in the morning, so if you go late, check whether the shutter is only half pulled down and do not assume they are closed.",
    ),
    (
        "停车的话别停在门口那条窄巷子里，里面经常有货车倒车进出，最好停到斜对面药店旁边的空地，走两步路就到了，也不会挡到别人。",
        "If you are parking, do not stop in the narrow alley by the entrance because trucks often back in and out; park on the open lot beside the pharmacy across the street, it is just a short walk and will not block anyone.",
    ),
    (
        "要是店里没有你要的充电线，就问一下老板，他柜台下面还放着一箱没拆封的配件。",
        "If they do not have the cable you need, ask the owner, he keeps an unopened box of accessories under the counter.",
    ),
    (
        "我得赶紧过去了，谢谢你指路，这么晚还能碰到人问清楚，真是帮了大忙。",
        "I should get going, thanks for the directions; it is lucky to find someone to ask this late, you really helped.",
    ),
];

/// 警频示例（译文, 原文, 说话人）：**最新的在前**，与游戏里
/// `police_broadcasts` 的顺序一致，绘制时按设置截取最近的若干条，最新一条贴底。
const SAMPLE_POLICE_BROADCASTS: &[(&str, &str, &str)] = &[
    (
        "各单位注意，最后位置在旧码头。",
        "All units, last seen at the old pier.",
        "dispatch",
    ),
    (
        "地面单位已到达旧码头入口，正在封锁两侧通道。",
        "Ground unit has reached the old pier entrance and is closing both access lanes.",
        "officer",
    ),
    (
        "收到，注意港口今晚有施工车辆进出，不要让无关车辆进入现场。",
        "Copy that, note there is construction traffic at the port tonight, keep unrelated vehicles out of the scene.",
        "dispatch",
    ),
    (
        "空中单位已抵达搜索区，码头东侧堆场发现一名可疑人员。",
        "Air unit is over the search area and spots a suspect in the yard east of the pier.",
        "heli",
    ),
    (
        "地面小队正从东侧包抄，请空中单位保持照明。",
        "Ground team is moving around from the east, air unit please keep the area lit.",
        "officer",
    ),
    (
        "通报：嫌犯可能换乘一辆深色厢式货车，车牌被遮挡。",
        "Advisory: the suspect may have switched to a dark box truck with an obscured plate.",
        "dispatch",
    ),
    (
        "在旧码头出口发现一辆熄火货车，驾驶室没有人。",
        "A stalled truck was found at the old pier exit with nobody in the cab.",
        "officer",
    ),
    (
        "空中单位看到有人沿防波堤向灯塔方向步行，请附近单位前往拦截。",
        "Air unit sees someone walking along the breakwater toward the lighthouse, nearby units please intercept.",
        "heli",
    ),
    (
        "所有单位注意，嫌犯已进入灯塔下方仓库，请求增援。",
        "All units, the suspect has entered the warehouse below the lighthouse, requesting backup.",
        "dispatch",
    ),
    (
        "增援已到，正准备进入仓库，请保持频道畅通。",
        "Backup has arrived and is about to enter the warehouse, please keep the channel clear.",
        "officer",
    ),
];

fn sample_caption(text: &str, original: &str, speaker: &str) -> Caption {
    Caption {
        audio_id: String::new(),
        podcast: false,
        predicted: false,
        cue: crate::radio::Cue {
            start: 0.0,
            end: 4.0,
            source: original.into(),
            translation: text.into(),
            speaker: speaker.into(),
        },
    }
}

/// 播客示例：电台与播客共用「电台与播客」这一块区域，靠 `podcast` 标记区分前缀。
fn sample_podcast_caption(text: &str, original: &str) -> Caption {
    Caption {
        podcast: true,
        ..sample_caption(text, original, "")
    }
}

/// 电台/播客历史句：取最近 `MAX_HISTORY` 条（与游戏 `StableCaption` 的保留上限
/// 一致），由近到远排列，供 `draw_preview_dialogue_stack` 先量最近的一块。
fn sample_dialogue_history() -> Vec<Caption> {
    SAMPLE_DIALOGUE_HISTORY
        .iter()
        .rev()
        .take(crate::caption_timing::MAX_HISTORY)
        .map(|line| {
            if line.podcast {
                sample_podcast_caption(line.translation, line.original)
            } else {
                sample_caption(line.translation, line.original, "")
            }
        })
        .collect()
}

/// NPC 历史句：同样取最近 `MAX_HISTORY` 条，由近到远排列。
fn sample_npc_history() -> Vec<Caption> {
    SAMPLE_NPC_HISTORY
        .iter()
        .rev()
        .take(crate::caption_timing::MAX_HISTORY)
        .map(|&(translation, original)| sample_caption(translation, original, ""))
        .collect()
}

/// 位置预览：把示例句排成一摞聊天式字幕（当前句 + 历史句），并返回实际画出的
/// 文字行数（主文本折行 + 可见的原文副行），供「可显示 N 行」读数直接使用。
///
/// 完全走游戏里那一套：`DialogueRows::measure` 量体、`clamp_to_lines` 截断、
/// `dialogue_blocks_that_fit` 决定放得下几条、`draw_dialogue_stack` 绘制——当前句
/// 保持满亮，历史句用 `caption_layout::history_alpha()`（75%）的亮度，与游戏内
/// 聊天式历史一致。`history` 由近到远排列；放不下的最旧几条不画。
fn draw_preview_dialogue_stack(
    surface: &mut Surface,
    panel: HudPanel,
    kind: Module,
    display: Display,
    history: &[Caption],
    current: &Caption,
) -> i32 {
    let edge = panel_edge(&panel);
    let available = (panel.bounds[3] - edge - panel_top_inset(&panel)).max(1);
    let current_rows = DialogueRows::measure(surface, current, display, kind, panel, None);
    // 历史旧句按游戏的口径过滤：量不出高度（整条不可见）的句子不画，也不占块位。
    let history_rows: Vec<DialogueRows> = history
        .iter()
        .map(|caption| DialogueRows::measure(surface, caption, display, kind, panel, None))
        .filter(|rows| rows.height() > 0)
        .collect();
    let heights: Vec<i32> = history_rows.iter().map(|rows| rows.height()).collect();
    let shown = caption_layout::dialogue_blocks_that_fit(
        Some(current_rows.height()),
        &heights,
        edge,
        available,
    );
    // 读数用同一套 `caption_layout` 块选择与行数统计，避免读数与画面两套口径。
    let mut metrics: Vec<(i32, i32)> = Vec::with_capacity(history_rows.len() + 1);
    if current_rows.height() > 0 {
        metrics.push((current_rows.height(), current_rows.visible_lines()));
    }
    metrics.extend(
        history_rows
            .iter()
            .map(|rows| (rows.height(), rows.visible_lines())),
    );
    let drawn_lines = caption_layout::stacked_lines_that_fit(&metrics, edge, available);
    let current_visible = usize::from(current_rows.height() > 0);
    let visible_history = history_rows.len();
    let history_shown = shown.saturating_sub(current_visible).min(visible_history);
    let mut blocks: Vec<DialogueBlock> = Vec::new();
    // 由近到远取放得下的历史句，倒过来排成「上面最旧、下面最新」，当前句垫底。
    let history_tier = if kind == Module::Npc {
        DialogueTier::HistoryDim
    } else {
        DialogueTier::History
    };
    let history_alpha = if kind == Module::Npc {
        DIM_ALPHA
    } else {
        caption_layout::history_alpha()
    };
    for rows in history_rows.into_iter().take(history_shown).rev() {
        blocks.push((rows, history_tier, history_alpha, DialogueHeader::None, 0));
    }
    blocks.push((current_rows, DialogueTier::Current, 255, DialogueHeader::None, 0));
    draw_dialogue_stack(surface, panel, &blocks, 255, None);
    // 上限兜底：历史块数受 `MAX_HISTORY` 约束，单块主文本 ≤ 2 行、原文副行 ≤ 1 行，
    // 所以整摞最多也就这么多行（实际还要受字幕带高度约束）。
    drawn_lines.min(caption_layout::preview_limits::dialogue_stack_lines())
}

fn paint_upstream_preview(
    surface: &mut Surface,
    elements: &[Element],
    bounds: Rect,
    preview_scale: f32,
    caption_fonts: bool,
    letter_spacing: i32,
) {
    let [width, height] = surface.size();
    if width < 1 || height < 1 {
        return;
    }
    // 上游内容按 1920×1080 设计像素排版（引擎已经按预览框的宽度重排过），这里
    // 画到预览画布上。比例先取视口比例（与真实 HUD 一致），再按内容包围盒
    // fit 一次：框比内容小就整块等比缩小，内容完整可见，不会被裁掉一半。
    let scale = upstream_preview_scale(preview_scale, [width, height], [bounds.w, bounds.h]);
    surface.set_letter_spacing((letter_spacing as f32 * scale).round() as i32);
    let mut painter = SurfacePainter {
        surface,
        scale,
        clip_stack: vec![[0, 0, width, height]],
        caption_fonts,
    };
    painter.draw(elements);
}

fn draw_sample(
    surface: &mut Surface,
    panel: HudPanel,
    module: Module,
    settings: &Settings,
    lyrics_mode: crate::settings::LyricsMode,
    preview_scale: f32,
) -> Option<i32> {
    let upstream_style = settings.subtitle_styles.police_card_style == PoliceCardStyle::Upstream;
    // 预览框画布宽换算回 1920×1080 设计宽度，上游引擎按框宽重排/折行。
    let design_width = preview_design_width(surface.size()[0], preview_scale);
    match module {
        Module::Dialogue => {
            // 电台与播客共用这一块区域：当前句（电台）亮着，前面几条历史句按
            // 游戏内聊天式历史的亮度（`history_alpha()`）显示，其中穿插播客，
            // 这样「电台：」「播客：」两个前缀都能看到。样式（字号、颜色、
            // 不透明度、前缀色）完全取设置里的值。
            let history = sample_dialogue_history();
            let current = sample_caption(SAMPLE_DIALOGUE.0, SAMPLE_DIALOGUE.1, "");
            Some(draw_preview_dialogue_stack(
                surface,
                panel,
                module,
                settings.channel_display(Channel::Radio),
                &history,
                &current,
            ))
        }
        Module::Npc => {
            let history = sample_npc_history();
            let current = sample_caption(SAMPLE_NPC.0, SAMPLE_NPC.1, "");
            Some(draw_preview_dialogue_stack(
                surface,
                panel,
                module,
                settings.channel_display(Channel::Npc),
                &history,
                &current,
            ))
        }
        Module::PoliceRadio => {
            let display = settings.channel_display(Channel::Police);
            if upstream_style {
                // 上游样式固定展示上游栈的并发效果（最多三行），不受
                // 「单条 / 多条最多保留」这两个原版设置影响。
                let mut items: Vec<upstream::CaptionItem> = Vec::new();
                for &(text, original, speaker) in SAMPLE_POLICE_BROADCASTS
                    .iter()
                    .take(settings.subtitle_styles.upstream_feed_limit())
                {
                    let caption = sample_caption(text, original, speaker);
                    if let Some(item) = upstream::item_from_caption(&caption, display, 0.0) {
                        items.push(item);
                    }
                }
                // 上游字幕栈的块数上限是 `MAX_UPSTREAM_CAPTION_LINES`（游戏里
                // `visibleCaptionInputs.slice(0, 3)`）：最多三块，每块最多两行
                // 文字（主行 + 原文副行）。
                let lines: i32 = items
                    .iter()
                    .map(|item| 1 + i32::from(item.show_english && !item.source_text.is_empty()))
                    .sum::<i32>()
                    .min(caption_layout::preview_limits::upstream_stack_lines());
                let look = upstream_radio_look(settings);
                if look.hidden() {
                    return Some(0);
                }
                let spacing = settings.subtitle_styles.blocks.police_radio.letter_spacing;
                surface.set_font_family(settings.subtitle_styles.blocks.police_radio.font_family());
                surface.set_latin_split(true);
                surface.set_letter_spacing(spacing);
                let frame = {
                    let metrics = SurfaceMetrics {
                        surface: std::cell::RefCell::new(surface),
                        caption_fonts: true,
                        look,
                        letter_spacing: spacing,
                    };
                    let mut engine = upstream::CaptionEngine::default();
                    // 宽度口径：预览按这块框自己的设计宽度排版（`design_width`），
                    // 与警情卡那边同一个口径；真实 HUD 用的是视口宽度（上限 620），
                    // 框比视口窄时预览才会收窄，其余情况两者完全一致。
                    engine.update(1.0, &items, true, design_width, false, &metrics)
                };
                paint_upstream_preview(
                    surface,
                    &frame.elements,
                    frame.bounds,
                    preview_scale,
                    true,
                    spacing,
                );
                return Some(lines);
            }
            if settings.subtitle_styles.police_feed == PoliceFeedMode::Recent {
                // 与游戏一致：按「多条最多保留」截取最近的若干条，最新一条贴底
                // （块式：竖线 + 标签独占一行），更早的走灰色内联旧行。
                // 条数再按游戏上限 `MAX_POLICE_RECENT_LINES` 兜一层底。
                let count = usize::from(settings.subtitle_styles.recent_police_lines())
                    .min(usize::from(
                        caption_layout::preview_limits::POLICE_RECENT_BLOCKS,
                    ))
                    .clamp(1, SAMPLE_POLICE_BROADCASTS.len());
                let broadcasts: Vec<Caption> = SAMPLE_POLICE_BROADCASTS[..count]
                    .iter()
                    .map(|&(text, original, speaker)| sample_caption(text, original, speaker))
                    .collect();
                let (_, _, _, lines) = draw_broadcasts(
                    surface,
                    panel,
                    broadcasts
                        .iter()
                        .enumerate()
                        .map(|(index, caption)| (caption, 0, if index == 0 { 0 } else { 240 })),
                    display,
                    None,
                    RadioFrame::full(),
                    None,
                    &[],
                    None,
                );
                Some(lines)
            } else {
                let &(text, original, speaker) = &SAMPLE_POLICE_BROADCASTS[0];
                let newest = sample_caption(text, original, speaker);
                let row = BroadcastRow::measure(surface, &newest, display, panel);
                let lines = row.lines;
                draw_caption(surface, panel, &newest, display, module);
                Some(lines)
            }
        }
        Module::PoliceStatus => {
            if upstream_style {
                let look = upstream_status_look(settings);
                if look.hidden() {
                    return None;
                }
                let spacing = settings.subtitle_styles.blocks.police_status.letter_spacing;
                surface
                    .set_font_family(settings.subtitle_styles.blocks.police_status.font_family());
                surface.set_latin_split(false);
                surface.set_letter_spacing(spacing);
                let status = upstream::preview_status();
                let frame = {
                    let metrics = SurfaceMetrics {
                        surface: std::cell::RefCell::new(surface),
                        caption_fonts: false,
                        look,
                        letter_spacing: spacing,
                    };
                    let mut engine = upstream::Engine::default();
                    // 宽度口径：预览按这块框自己的设计宽度排版（`design_width`），
                    // 引擎内部再夹到上游自己的上限 300 设计像素——所以框宽 ≥300 时
                    // 预览与真实 HUD 逐像素一致（真实 HUD 固定走 300），框宽 <300
                    // 时预览收窄，卡片按框重排。和警频那边是同一套口径。
                    engine.update(
                        Input {
                            wall: 1.0,
                            audio_now: 1.0,
                            reduced_motion: true,
                            caption_visible: false,
                            has_video_area: true,
                            width_limit: design_width,
                        },
                        Some(&status),
                        &[],
                        &metrics,
                    )
                };
                paint_upstream_preview(
                    surface,
                    &frame.elements,
                    frame.bounds,
                    preview_scale,
                    false,
                    spacing,
                );
                return None;
            }
            draw_card(
                surface,
                panel,
                &sample_display_card(),
                Duration::ZERO,
                card_review_window(settings.subtitle_styles.police_idle_seconds()),
                0,
                CardFooter::default(),
                &std::collections::HashMap::new(),
                Instant::now(),
                255,
                &[],
                &mut Vec::new(),
                &mut Vec::new(),
            );
            None
        }
        Module::Lyrics => {
            // 三句歌词正好铺满滚动窗口看得见的三行（上一句 / 当前句 / 下一句）：
            // 更外侧的 ±2 槽位在游戏里透明度为 0，不画。读数取 `drawn_lines`，只数
            // 歌词行（主行 + 原文副行），标题与歌手不计入；压矮进入单行 / 紧凑模式
            // 时只画 1 行，读数跟着变 1。
            let cues = [
                sample_caption("路灯在身后亮起", "The streetlights come on", "").cue,
                sample_caption("沿着海岸走到天亮", "Follow the coast until dawn", "").cue,
                sample_caption("风还没停", "The wind keeps blowing", "").cue,
            ];
            let song = std::sync::Arc::new(crate::radio::Song {
                id: String::new(),
                title: "沿海夜路".into(),
                artist: "示例歌手".into(),
                cues: cues.to_vec().into(),
            });
            let mode = lyrics_mode;
            let now = Instant::now();
            let mut view = lyrics_view::View::default();
            view.update(
                now,
                Some(crate::radio::Lyrics {
                    song,
                    index: 1,
                    prev: Some(0),
                    next: Some(2),
                    active: true,
                    show_neighbors: true,
                    progress: Some(5500),
                }),
                mode,
                false,
            );
            view.draw(
                surface,
                panel,
                settings.channel_display(Channel::Music),
                mode,
                now,
                true,
            );
            Some(view.drawn_lines())
        }
    }
}

#[cfg(test)]
mod preview_sample_tests {
    use super::*;

    /// 预览样本数量足够填满高框，同时历史句不超过游戏 `MAX_HISTORY` 上限。
    #[test]
    fn 预览样本数量足够且不超过游戏历史上限() {
        assert!(SAMPLE_DIALOGUE_HISTORY.len() >= 12);
        assert!(SAMPLE_NPC_HISTORY.len() >= 12);
        assert!(
            SAMPLE_POLICE_BROADCASTS.len() >= usize::from(crate::settings::MAX_POLICE_RECENT_LINES)
        );
        assert_eq!(
            sample_dialogue_history().len(),
            crate::caption_timing::MAX_HISTORY
        );
        assert_eq!(
            sample_npc_history().len(),
            crate::caption_timing::MAX_HISTORY
        );
        // 当前句 1 行 + 历史句按 2 行估：可用 382 时由框高选出 4 条历史 + 当前 = 9 行，
        // 不会在样本耗尽前提前停住。
        let blocks: Vec<(i32, i32)> = std::iter::once((38, 1))
            .chain(sample_dialogue_history().iter().map(|_| (76, 2)))
            .collect();
        assert_eq!(caption_layout::stacked_lines_that_fit(&blocks, 9, 382), 9);
        assert!(blocks.len() > 5);
    }

    /// 缓存键不能带位置：只挪位置不重排文字（DirectWrite 排版很贵，
    /// 每拖动一下都重排一遍，拖动会卡成幻灯片）。
    #[test]
    fn 位置变了不触发重排() {
        let settings = Settings::default();
        let panel = HudPanel::place(Module::Dialogue, [1920, 1080], &settings, None);
        let mut moved = panel;
        moved.bounds[0] += 320;
        moved.bounds[1] += 140;
        let key = preview_key(Module::Dialogue, [160, 90], &panel, &settings, None);
        assert_eq!(
            key,
            preview_key(Module::Dialogue, [160, 90], &moved, &settings, None)
        );
        // 框的尺寸变了就是内容变了，必须重排。
        assert_ne!(
            key,
            preview_key(Module::Dialogue, [160, 96], &moved, &settings, None)
        );
        // 样式变了（字号）也必须重排。
        let mut bigger = settings.clone();
        // 默认 text_size 就是 30：拿 30 当「改大了」等于没改，换成 40。
        bigger
            .subtitle_styles
            .blocks
            .get_mut(Module::Dialogue)
            .text_size
            .replace(40);
        assert_ne!(
            key,
            preview_key(Module::Dialogue, [160, 90], &moved, &bigger, None)
        );
    }

    /// 拖动中按固定间隔重排；松手后一定要重排到最终状态。
    #[test]
    fn 拖动中重排按间隔节流() {
        let mut painter = PreviewPainter::default();
        // 不在拖动中：随时可以重排。
        assert!(painter.may_relayout());
        painter.begin_drag();
        assert!(painter.may_relayout());
        painter.last_relayout = Some(Instant::now());
        // 刚排过：这一段时间沿用上一帧，画面与读数都出自那一帧。
        assert!(!painter.may_relayout());
        // 松手：下一次绘制必须重排到最终状态。
        painter.end_drag();
        assert!(painter.may_relayout());
    }
}
