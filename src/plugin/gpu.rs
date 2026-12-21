//! GPU 渲染后端：D3D11 + DXGI flip 交换链 + Direct2D 1.1 设备上下文 + DirectWrite + DirectComposition。
//!
//! 所有 overlay 窗口（警情卡、警频字幕、经典字幕、电台歌词、NPC 对白）共用这一套 GPU 路径：
//! `Surface` 的 GPU 后端把 fill / text / lyric_text / music_note / shadowed_text 画进各自窗口的
//! DirectComposition 交换链；`Element` 描述层由 [`D2DPainter`] 逐变体画成 Direct2D 图元。
//! 初始化失败或运行时出错时由 `overlay.rs` 切回 GDI 回退（现有 DIB + `UpdateLayeredWindow`）。
//!
//! 字体清晰度约定：
//! - 复用 `font_render::Engine` 的私有字体集合（HearClear-fonts 下的思源黑体 / Roboto Condensed）
//!   与字重映射（随包字体用真实 Medium 字重，不合成加粗），文本布局与 `Metrics` 口径完全不变；
//! - 抗锯齿固定为灰度（`D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`），透明预乘表面上不用 ClearType；
//! - 渲染模式默认 `DWRITE_RENDERING_MODE_GDI_CLASSIC`（grid-fit，贴近 GDI 锐度），可用
//!   `HEARCLEAR_TEXT_RENDER=gdi_classic|gdi_natural|natural|natural_symmetric|aliased` 实机对比；
//! - 所有文字原点都是已取整的物理像素，Direct2D 设备上下文 DPI 固定 96（1 DIP = 1 物理像素），
//!   不对已栅格化的文字做任何二次缩放/超采样。

use super::{
    alpha::{Surface, LEFT, MIDDLE, SINGLE},
    font_render,
    overlay::{
        alpha_byte, bgr, dash_subpaths, intersect, rect_to_device, rounded_rect_outline,
        shadow_level,
    },
};
use crate::police_status::upstream::{
    Color, Element, Painter, Rect, ShadowTap, Stroke, TextRun, VAlign, Weight,
};
use crate::present_policy::{
    classify_device_fault, classify_present_code, DeviceFault, PresentOutcome,
};
use std::{collections::HashMap, ffi::c_void, mem::ManuallyDrop, rc::Rc};
use windows::{
    core::Interface,
    Foundation::Numerics::Matrix3x2,
    Win32::{
        Foundation::{BOOL, HMODULE as WinModule, HWND as WinHwnd},
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0,
                D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
            },
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
            },
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
                IDCompositionVisual,
            },
            DirectWrite::{
                IDWriteFactory2, IDWriteRenderingParams, DWRITE_GRID_FIT_MODE_ENABLED,
                DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE, DWRITE_RENDERING_MODE_ALIASED,
                DWRITE_RENDERING_MODE_GDI_CLASSIC, DWRITE_RENDERING_MODE_GDI_NATURAL,
                DWRITE_RENDERING_MODE_NATURAL, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            },
            Dxgi::Common::{
                DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
            },
            Dxgi::{
                CreateDXGIFactory2, IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIOutput,
                IDXGISurface, IDXGISwapChain1, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT,
                DXGI_PRESENT_DO_NOT_WAIT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                DXGI_USAGE_RENDER_TARGET_OUTPUT,
            },
        },
        UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOOWNERZORDER},
    },
};

const TAU: f32 = std::f32::consts::TAU;
const ICON_SIZE: usize = 40;

/// `HEARCLEAR_RENDER=auto|gpu|gdi`：默认 auto（优先 GPU，失败回退 GDI）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RenderMode {
    Auto,
    Gpu,
    Gdi,
}

pub(super) fn render_preference() -> RenderMode {
    match std::env::var("HEARCLEAR_RENDER") {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "gdi" => RenderMode::Gdi,
            "gpu" => RenderMode::Gpu,
            _ => RenderMode::Auto,
        },
        Err(_) => RenderMode::Auto,
    }
}

/// `HEARCLEAR_TEXT_RENDER=gdi_classic|gdi_natural|natural|natural_symmetric|aliased`。
/// 默认 `gdi_classic`：grid-fit 与 GDI 一致，小字号（CJK 15–18px）通常最锐。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextRenderMode {
    GdiClassic,
    GdiNatural,
    Natural,
    NaturalSymmetric,
    Aliased,
}

impl TextRenderMode {
    fn from_env() -> Self {
        match std::env::var("HEARCLEAR_TEXT_RENDER") {
            Ok(value) => match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
                "gdi_natural" => Self::GdiNatural,
                "natural" => Self::Natural,
                "natural_symmetric" => Self::NaturalSymmetric,
                "aliased" => Self::Aliased,
                "gdi_classic" | "classic" => Self::GdiClassic,
                _ => Self::GdiClassic,
            },
            Err(_) => Self::GdiClassic,
        }
    }

    fn rendering_mode(self) -> DWRITE_RENDERING_MODE {
        match self {
            Self::GdiClassic => DWRITE_RENDERING_MODE_GDI_CLASSIC,
            Self::GdiNatural => DWRITE_RENDERING_MODE_GDI_NATURAL,
            Self::Natural => DWRITE_RENDERING_MODE_NATURAL,
            Self::NaturalSymmetric => DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            Self::Aliased => DWRITE_RENDERING_MODE_ALIASED,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::GdiClassic => "gdi_classic",
            Self::GdiNatural => "gdi_natural",
            Self::Natural => "natural",
            Self::NaturalSymmetric => "natural_symmetric",
            Self::Aliased => "aliased",
        }
    }
}

/// 共享的 GPU 设备：一个 D3D11 设备 + 一个 D2D 设备 + 一个 DirectComposition 设备。
/// 每个窗口在自己的 `GpuSurface` 里创建交换链 / 设备上下文 / 视觉树。
pub(super) struct GpuDevice {
    d3d: ID3D11Device,
    _context: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    d2d_device: ID2D1Device,
    d2d_factory: ID2D1Factory,
    dcomp: IDCompositionDevice,
    rendering_params: Option<IDWriteRenderingParams>,
    text_mode: TextRenderMode,
    adapter_name: String,
}

impl GpuDevice {
    pub(super) fn new() -> Result<Rc<Self>, String> {
        // GPU 路径的文字一定要走 DirectWrite（私有字体 + 灰度 AA + grid-fit），
        // 拿不到 DirectWrite 就直接让上层回退 GDI。
        let engine = font_render::engine().ok_or_else(|| "DirectWrite 未初始化".to_owned())?;
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut level = D3D_FEATURE_LEVEL(0);
            let mut context: Option<ID3D11DeviceContext> = None;
            let levels = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                None::<&WinModule>,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .map_err(|error| format!("D3D11CreateDevice 失败: {error}"))?;
            let d3d = device.ok_or_else(|| "D3D11CreateDevice 没有返回设备".to_owned())?;
            let context = context.ok_or_else(|| "D3D11CreateDevice 没有返回上下文".to_owned())?;
            let dxgi: IDXGIDevice = d3d
                .cast()
                .map_err(|error| format!("IDXGIDevice 查询失败: {error}"))?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
                .map_err(|error| format!("CreateDXGIFactory2 失败: {error}"))?;
            let d2d_device: ID2D1Device = D2D1CreateDevice(
                &dxgi,
                Some(&D2D1_CREATION_PROPERTIES {
                    threadingMode: D2D1_THREADING_MODE_SINGLE_THREADED,
                    debugLevel: D2D1_DEBUG_LEVEL_NONE,
                    options: D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
                }),
            )
            .map_err(|error| format!("D2D1CreateDevice 失败: {error}"))?;
            let d2d_factory = d2d_device
                .GetFactory()
                .map_err(|error| format!("ID2D1Factory 获取失败: {error}"))?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)
                .map_err(|error| format!("DCompositionCreateDevice 失败: {error}"))?;
            let text_mode = TextRenderMode::from_env();
            let rendering_params = create_rendering_params(engine.write_factory(), text_mode);
            let adapter_name = dxgi
                .GetAdapter()
                .ok()
                .and_then(|adapter| adapter.GetDesc().ok())
                .map(|desc| {
                    desc.Description
                        .iter()
                        .take_while(|&&unit| unit != 0)
                        .filter_map(|&unit| char::from_u32(u32::from(unit)))
                        .collect::<String>()
                })
                .unwrap_or_default();
            Ok(Rc::new(Self {
                d3d,
                _context: context,
                factory,
                d2d_device,
                d2d_factory,
                dcomp,
                rendering_params,
                text_mode,
                adapter_name,
            }))
        }
    }

    pub(super) fn description(&self) -> String {
        let adapter = if self.adapter_name.is_empty() {
            "D3D11"
        } else {
            self.adapter_name.as_str()
        };
        format!(
            "D3D11/D2D1.1/DirectComposition, adapter={adapter}, text={}, antialias=grayscale{}",
            self.text_mode.label(),
            if self.rendering_params.is_some() {
                ""
            } else {
                ", text-params=default"
            },
        )
    }

    /// 重建前检查设备状态：DXGI 工厂是否仍是当前工厂，DirectComposition 设备是否可用。
    pub(super) fn healthy(&self) -> bool {
        unsafe {
            self.factory.IsCurrent().as_bool()
                && self
                    .dcomp
                    .CheckDeviceState()
                    .is_ok_and(|state| state.as_bool())
        }
    }
}

fn create_rendering_params(
    factory: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    mode: TextRenderMode,
) -> Option<IDWriteRenderingParams> {
    unsafe {
        // 灰度抗锯齿的常规参数：gamma 1.8、对比度增强 0.5（灰度 1.0）、ClearType 级别 0、
        // 像素几何 FLAT。渲染模式由 HEARCLEAR_TEXT_RENDER 选择，grid-fit 开启以保持小字锐度。
        if let Ok(factory2) = factory.cast::<IDWriteFactory2>() {
            if let Ok(params) = factory2.CreateCustomRenderingParams(
                1.8,
                0.5,
                1.0,
                0.0,
                DWRITE_PIXEL_GEOMETRY_FLAT,
                mode.rendering_mode(),
                DWRITE_GRID_FIT_MODE_ENABLED,
            ) {
                if let Ok(base) = params.cast::<IDWriteRenderingParams>() {
                    return Some(base);
                }
            }
        }
        factory
            .CreateCustomRenderingParams(
                1.8,
                0.5,
                0.0,
                DWRITE_PIXEL_GEOMETRY_FLAT,
                mode.rendering_mode(),
            )
            .ok()
    }
}

/// 持久后台位图待清空区域：整帧重画清全部，逐行更新只清变化行带。
#[derive(Clone, Copy)]
enum PendingClear {
    Full,
    Band([i32; 4]),
}

/// 单个 overlay 窗口的 GPU 画布：交换链 + D2D 设备上下文 + DirectComposition 视觉树。
pub(super) struct GpuSurface {
    device: Rc<GpuDevice>,
    hwnd: WinHwnd,
    swap_chain: IDXGISwapChain1,
    /// 交换链 backbuffer 对应的 D2D 位图（直接模式画在它上面；持久模式只用于拷回）。
    target: Option<ID2D1Bitmap1>,
    context: ID2D1DeviceContext,
    composition_target: IDCompositionTarget,
    visual: IDCompositionVisual,
    brush: ID2D1SolidColorBrush,
    /// 交换链缓冲尺寸（只增不减，与 `Surface` 的容量一致）。
    buffer: [i32; 2],
    drawing: bool,
    /// 首次故障决定后续处理：可恢复走重建，致命退 GDI。
    fault: Option<DeviceFault>,
    /// 持久后台位图模式（歌词窗口逐行脏区重画用）：所有绘制先落到 `backing`，
    /// `present` 时整块复制到交换链。其它窗口保持直接画交换链。
    retained: bool,
    /// 持久后台位图（容量大小；既是渲染目标也可作为拷贝源）。
    backing: Option<ID2D1Bitmap1>,
    /// 本帧开始前需要清空的范围（`clear()` 记下，第一次真正绘制前执行）。
    pending_clear: Option<PendingClear>,
    window: Option<[i32; 4]>,
    layer: Option<ID2D1Layer>,
    round_cap: Option<ID2D1StrokeStyle>,
    flat_cap: Option<ID2D1StrokeStyle>,
    icons: HashMap<String, ID2D1Bitmap1>,
}

impl GpuSurface {
    pub(super) fn new(
        hwnd: isize,
        width: i32,
        height: i32,
        device: Rc<GpuDevice>,
    ) -> Result<Self, String> {
        if width <= 0 || height <= 0 {
            return Err("GPU 画布尺寸必须为正".to_owned());
        }
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width as u32,
                Height: height as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = device
                .factory
                .CreateSwapChainForComposition(&device.d3d, &desc, None::<&IDXGIOutput>)
                .map_err(|error| format!("CreateSwapChainForComposition 失败: {error}"))?;
            let context = device
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|error| format!("CreateDeviceContext 失败: {error}"))?;
            // 所有布局坐标都是物理像素：D2D 的 DIP 固定 1:1，且文字只用灰度抗锯齿。
            context.SetDpi(96.0, 96.0);
            context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(params) = device.rendering_params.as_ref() {
                context.SetTextRenderingParams(params);
            }
            let transparent = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            let brush = context
                .CreateSolidColorBrush(&transparent, None)
                .map_err(|error| format!("CreateSolidColorBrush 失败: {error}"))?;
            let hwnd = WinHwnd(hwnd as *mut c_void);
            let visual = device
                .dcomp
                .CreateVisual()
                .map_err(|error| format!("CreateVisual 失败: {error}"))?;
            visual
                .SetContent(&swap_chain)
                .map_err(|error| format!("Visual::SetContent 失败: {error}"))?;
            let composition_target = device
                .dcomp
                .CreateTargetForHwnd(hwnd, BOOL(1))
                .map_err(|error| format!("CreateTargetForHwnd 失败: {error}"))?;
            composition_target
                .SetRoot(&visual)
                .map_err(|error| format!("CompositionTarget::SetRoot 失败: {error}"))?;
            device
                .dcomp
                .Commit()
                .map_err(|error| format!("DirectComposition Commit 失败: {error}"))?;
            let mut surface = Self {
                device,
                hwnd,
                swap_chain,
                target: None,
                context,
                composition_target,
                visual,
                brush,
                buffer: [width, height],
                drawing: false,
                fault: None,
                retained: false,
                backing: None,
                pending_clear: None,
                window: None,
                layer: None,
                round_cap: None,
                flat_cap: None,
                icons: HashMap::new(),
            };
            surface.create_target()?;
            Ok(surface)
        }
    }

    pub(super) fn fault(&self) -> Option<DeviceFault> {
        self.fault
    }

    fn record_fault(&mut self, fault: DeviceFault) {
        // 第一次故障定性为准：设备丢失后后续调用往往报别的错，不能把可恢复
        // 覆盖成致命而跳过重建。
        if self.fault.is_none() {
            self.fault = Some(fault);
        }
    }

    fn record_error(&mut self, error: &windows::core::Error) -> PresentOutcome {
        let fault = classify_device_fault(error.code().0);
        self.record_fault(fault);
        match fault {
            DeviceFault::Recoverable => PresentOutcome::Recoverable,
            DeviceFault::Fatal => PresentOutcome::Fatal,
        }
    }

    fn fault_outcome(&self) -> PresentOutcome {
        match self.fault {
            Some(DeviceFault::Recoverable) => PresentOutcome::Recoverable,
            _ => PresentOutcome::Fatal,
        }
    }

    /// 打开歌词窗口的持久后台位图模式（逐行脏区重画）。
    pub(super) fn set_retained(&mut self) {
        if !self.retained {
            self.retained = true;
            self.pending_clear = Some(PendingClear::Full);
        }
    }

    /// 是否可以在本帧只重画某个行带（持久位图已存在且本帧还没开始绘制）。
    pub(super) fn can_partial_band(&self) -> bool {
        self.retained && self.backing.is_some() && self.fault.is_none() && !self.drawing
    }

    /// 把本帧的整帧清空改成「只清空这个行带」；调用方之后只重画该行带。
    pub(super) fn mark_partial_band(&mut self, band: [i32; 4]) {
        if !self.can_partial_band() {
            return;
        }
        if matches!(self.pending_clear, Some(PendingClear::Full)) {
            self.pending_clear = Some(PendingClear::Band(band));
        }
    }

    fn create_target(&mut self) -> Result<(), String> {
        unsafe {
            let back: IDXGISurface = match self.swap_chain.GetBuffer(0) {
                Ok(back) => back,
                Err(error) => {
                    self.record_fault(classify_device_fault(error.code().0));
                    return Err(format!("IDXGISwapChain::GetBuffer 失败: {error}"));
                }
            };
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let target = match self
                .context
                .CreateBitmapFromDxgiSurface(&back, Some(&props))
            {
                Ok(target) => target,
                Err(error) => {
                    self.record_fault(classify_device_fault(error.code().0));
                    return Err(format!("CreateBitmapFromDxgiSurface 失败: {error}"));
                }
            };
            self.target = Some(target);
            Ok(())
        }
    }

    /// 释放所有 backbuffer 引用（EndDraw → SetTarget(None) → 位图），
    /// 之后才能安全调用 `ResizeBuffers` 或丢弃整条交换链。
    fn release_targets(&mut self) {
        if self.drawing {
            let ended = unsafe { self.context.EndDraw(None, None) };
            self.drawing = false;
            if let Err(error) = ended {
                self.record_fault(classify_device_fault(error.code().0));
            }
        }
        unsafe {
            let _ = self.context.SetTarget(None::<&ID2D1Image>);
        }
        self.target = None;
        self.backing = None;
        self.pending_clear = None;
    }

    /// 释放交换链/视觉树/合成目标的引用（重建或销毁前按此顺序清理）。
    fn release_composition(&mut self) {
        self.release_targets();
        unsafe {
            let _ = self.visual.SetContent(None::<&windows::core::IUnknown>);
            let _ = self
                .composition_target
                .SetRoot(None::<&IDCompositionVisual>);
        }
    }

    /// 交换链缓冲只在变大时重建（与 `Surface` 容量只增不减的策略一致）。
    pub(super) fn resize(&mut self, width: i32, height: i32) -> Result<(), String> {
        let width = width.max(self.buffer[0]);
        let height = height.max(self.buffer[1]);
        if width <= self.buffer[0] && height <= self.buffer[1] {
            return Ok(());
        }
        if self.fault.is_some() {
            return Err("GPU 画布已失效".to_owned());
        }
        // ResizeBuffers 前确保释放所有 backbuffer 引用：先 EndDraw，再 SetTarget(None)，
        // 然后才释放 D2D 目标位图与持久后台位图。
        self.release_targets();
        let resized = unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                width as u32,
                height as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        };
        if let Err(error) = resized {
            let fault = classify_device_fault(error.code().0);
            self.record_fault(fault);
            return Err(format!("ResizeBuffers 失败: {error}"));
        }
        self.buffer = [width, height];
        if let Err(error) = self.create_target() {
            return Err(error);
        }
        if self.retained {
            self.pending_clear = Some(PendingClear::Full);
        }
        Ok(())
    }

    fn ensure_backing(&mut self) -> bool {
        if self.backing.is_some() {
            return true;
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            // 目标位图同时作为拷贝源：不能带 CANNOT_DRAW。
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let created = unsafe {
            self.context.CreateBitmap(
                D2D_SIZE_U {
                    width: self.buffer[0] as u32,
                    height: self.buffer[1] as u32,
                },
                None,
                0,
                &props,
            )
        };
        match created {
            Ok(bitmap) => {
                self.backing = Some(bitmap);
                self.pending_clear = Some(PendingClear::Full);
                true
            }
            Err(error) => {
                self.record_fault(classify_device_fault(error.code().0));
                false
            }
        }
    }

    /// 在当前 target 上执行本帧待清空区域（整帧或某个行带）。
    ///
    /// 行带清空不能依赖 `Clear`（它会清整张目标），改用 COPY 混合把透明色
    /// 直接写进裁剪后的矩形，其它行的像素保持原样。
    fn apply_pending_clear(&mut self) {
        let Some(clear) = self.pending_clear.take() else {
            return;
        };
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        match clear {
            PendingClear::Full => unsafe {
                self.context
                    .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                self.context.Clear(Some(&transparent));
            },
            PendingClear::Band(band) => {
                let canvas = [0, 0, self.buffer[0], self.buffer[1]];
                let band = intersect(band, canvas);
                if band[0] >= band[2] || band[1] >= band[3] {
                    return;
                }
                let rect = device_rect(band);
                unsafe {
                    self.context
                        .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED);
                    self.context.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                    self.brush.SetColor(&transparent);
                    self.context.FillRectangle(&rect, &self.brush);
                    self.context
                        .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                    self.context.PopAxisAlignedClip();
                }
            }
        }
    }

    fn ensure_draw(&mut self) -> bool {
        if self.fault.is_some() {
            return false;
        }
        if self.drawing {
            return true;
        }
        if self.retained {
            if !self.ensure_backing() {
                return false;
            }
            let Some(backing) = self.backing.as_ref() else {
                self.record_fault(DeviceFault::Fatal);
                return false;
            };
            unsafe {
                self.context.SetTarget(backing);
                self.context.BeginDraw();
            }
            self.drawing = true;
            self.apply_pending_clear();
            return true;
        }
        let Some(target) = self.target.as_ref() else {
            self.record_fault(DeviceFault::Fatal);
            return false;
        };
        unsafe {
            self.context.SetTarget(target);
            self.context.BeginDraw();
        }
        self.drawing = true;
        true
    }

    pub(super) fn clear(&mut self) {
        if self.fault.is_some() {
            return;
        }
        if self.retained {
            // 持久模式：先记下整帧清空，等知道本帧有没有行带请求后再执行。
            self.pending_clear = Some(PendingClear::Full);
            return;
        }
        if !self.ensure_draw() {
            return;
        }
        unsafe {
            self.context
                .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            let transparent = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            self.context.Clear(Some(&transparent));
        }
    }

    /// 结束本帧绘制、定位窗口并提交交换链。
    ///
    /// `Present(0, DXGI_PRESENT_DO_NOT_WAIT)` 不阻塞游戏线程；返回
    /// `DXGI_ERROR_WAS_STILL_DRAWING` 时本帧没提交但不算失败（`Retry`），
    /// 设备丢失码走 `Recoverable` 重建，其余错误按 `Fatal` 退 GDI。
    pub(super) fn present(&mut self, x: i32, y: i32, view: [i32; 2]) -> PresentOutcome {
        if self.fault.is_some() {
            return self.fault_outcome();
        }
        if self.retained {
            if self.pending_clear.is_some() && !self.ensure_draw() {
                return self.fault_outcome();
            }
            if self.drawing {
                let ended = unsafe { self.context.EndDraw(None, None) };
                self.drawing = false;
                if let Err(error) = ended {
                    return self.record_error(&error);
                }
            }
            // 把持久后台位图整块复制到交换链 backbuffer：SOURCE_COPY 连透明像素一起覆盖，
            // 不依赖 backbuffer 上一帧内容（flip 模型双缓冲内容不可依赖）。
            let Some(swap_target) = self.target.as_ref() else {
                self.record_fault(DeviceFault::Fatal);
                return PresentOutcome::Fatal;
            };
            let Some(backing) = self.backing.as_ref() else {
                self.record_fault(DeviceFault::Fatal);
                return PresentOutcome::Fatal;
            };
            let failure = unsafe {
                self.context.SetTarget(swap_target);
                self.context.BeginDraw();
                // DrawImage 本身不返回 HRESULT，出错由 EndDraw 报出来。
                self.context.DrawImage(
                    backing,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    D2D1_COMPOSITE_MODE_SOURCE_COPY,
                );
                self.context.EndDraw(None, None).err()
            };
            if let Some(error) = failure {
                return self.record_error(&error);
            }
        } else if self.drawing {
            let ended = unsafe { self.context.EndDraw(None, None) };
            self.drawing = false;
            if let Err(error) = ended {
                return self.record_error(&error);
            }
        }
        let rect = [x, y, view[0], view[1]];
        if self.window != Some(rect) {
            // GPU 窗口不再用 UpdateLayeredWindow 定位，改为普通 SetWindowPos；
            // 保持 topmost / 不抢焦点 / 不改变 Z 顺序所有权。
            let positioned = unsafe {
                SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    view[0],
                    view[1],
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            };
            if positioned.is_err() {
                self.record_fault(DeviceFault::Fatal);
                return PresentOutcome::Fatal;
            }
            self.window = Some(rect);
        }
        // 同步间隔 0 + DO_NOT_WAIT：不阻塞主循环，节拍交给 FramePacer 的刷新率相位。
        let code = unsafe {
            self.swap_chain
                .Present(0, DXGI_PRESENT(0) | DXGI_PRESENT_DO_NOT_WAIT)
        }
        .0;
        match classify_present_code(code) {
            PresentOutcome::Presented => PresentOutcome::Presented,
            PresentOutcome::Retry => PresentOutcome::Retry,
            PresentOutcome::Recoverable => {
                self.record_fault(DeviceFault::Recoverable);
                PresentOutcome::Recoverable
            }
            PresentOutcome::Fatal => {
                self.record_fault(DeviceFault::Fatal);
                PresentOutcome::Fatal
            }
        }
    }

    /// 在给定裁剪区内执行一段绘制：先与交换链缓冲取交集，再压入 D2D 轴对齐裁剪。
    fn clipped(&mut self, clip: [i32; 4], draw: impl FnOnce(&mut Self)) {
        if self.fault.is_some() {
            return;
        }
        let canvas = [0, 0, self.buffer[0], self.buffer[1]];
        let clip = intersect(clip, canvas);
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return;
        }
        if !self.ensure_draw() {
            return;
        }
        let rect = device_rect(clip);
        unsafe {
            self.context
                .PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED);
        }
        draw(self);
        unsafe {
            self.context.PopAxisAlignedClip();
        }
    }

    /// 预乘混合的实心矩形；`color` 为 BGRA（直通色 + alpha）。
    pub(super) fn fill(&mut self, bounds: [i32; 4], color: [u8; 4], clip: Option<[i32; 4]>) {
        let canvas = [0, 0, self.buffer[0], self.buffer[1]];
        let clip = clip.map_or(canvas, |clip| intersect(clip, canvas));
        let color = bgra_color(color);
        self.clipped(clip, |gpu| {
            let rect = device_rect(intersect(bounds, canvas));
            if rect.left < rect.right && rect.top < rect.bottom {
                unsafe {
                    gpu.brush.SetColor(&color);
                    gpu.context.FillRectangle(&rect, &gpu.brush);
                }
            }
        });
    }

    fn ensure_stroke_styles(&mut self) -> bool {
        if self.round_cap.is_some() && self.flat_cap.is_some() {
            return true;
        }
        let make = |start: D2D1_CAP_STYLE, end: D2D1_CAP_STYLE, join: D2D1_LINE_JOIN| unsafe {
            self.device.d2d_factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: start,
                    endCap: end,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: join,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )
        };
        if self.round_cap.is_none() {
            match make(
                D2D1_CAP_STYLE_ROUND,
                D2D1_CAP_STYLE_ROUND,
                D2D1_LINE_JOIN_ROUND,
            ) {
                Ok(style) => self.round_cap = Some(style),
                Err(error) => {
                    self.record_fault(classify_device_fault(error.code().0));
                    return false;
                }
            }
        }
        if self.flat_cap.is_none() {
            match make(
                D2D1_CAP_STYLE_FLAT,
                D2D1_CAP_STYLE_FLAT,
                D2D1_LINE_JOIN_ROUND,
            ) {
                Ok(style) => self.flat_cap = Some(style),
                Err(error) => {
                    self.record_fault(classify_device_fault(error.code().0));
                    return false;
                }
            }
        }
        true
    }

    fn path_from_points(&self, points: &[(f32, f32)], closed: bool) -> Option<ID2D1PathGeometry> {
        if points.len() < 2 {
            return None;
        }
        unsafe {
            let geometry = self.device.d2d_factory.CreatePathGeometry().ok()?;
            let sink = geometry.Open().ok()?;
            sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: points[0].0,
                    y: points[0].1,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            for &(x, y) in &points[1..] {
                sink.AddLine(D2D_POINT_2F { x, y });
            }
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
            sink.Close().ok()?;
            Some(geometry)
        }
    }

    /// 圆角矩形填充（`radius` 为设备像素，按半宽/半高夹取，与 GDI 距离场口径一致）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_rounded(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        color: D2D1_COLOR_F,
        clip: [i32; 4],
    ) {
        if right <= left || bottom <= top {
            return;
        }
        self.clipped(clip, |gpu| {
            let radius = radius.clamp(
                0.0,
                ((right - left) * 0.5).min((bottom - top) * 0.5).max(0.0),
            );
            let rounded = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left,
                    top,
                    right,
                    bottom,
                },
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                gpu.brush.SetColor(&color);
                gpu.context.FillRoundedRectangle(&rounded, &gpu.brush);
            }
        });
    }

    /// 圆角矩形描边：几何已由调用方按 Qt 内侧描边缩进，D2D 在这一轮廓上居中描边。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stroke_rounded(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        stroke_width: f32,
        color: D2D1_COLOR_F,
        clip: [i32; 4],
    ) {
        if right <= left || bottom <= top || stroke_width <= 0.0 {
            return;
        }
        self.clipped(clip, |gpu| {
            let radius = radius.clamp(
                0.0,
                ((right - left) * 0.5).min((bottom - top) * 0.5).max(0.0),
            );
            let rounded = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left,
                    top,
                    right,
                    bottom,
                },
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                gpu.brush.SetColor(&color);
                gpu.context
                    .DrawRoundedRectangle(&rounded, &gpu.brush, stroke_width, None);
            }
        });
    }

    /// 折线描边：`round_caps` 为 true 时圆头圆角（实线），false 时平头圆角（虚线）。
    pub(super) fn stroke_polyline(
        &mut self,
        points: &[(f32, f32)],
        closed: bool,
        stroke_width: f32,
        color: D2D1_COLOR_F,
        clip: [i32; 4],
        round_caps: bool,
    ) {
        if points.len() < 2 || stroke_width <= 0.0 {
            return;
        }
        if self.ensure_stroke_styles() {
            self.clipped(clip, |gpu| {
                let Some(geometry) = gpu.path_from_points(points, closed) else {
                    return;
                };
                let style = if round_caps {
                    gpu.round_cap.as_ref()
                } else {
                    gpu.flat_cap.as_ref()
                };
                unsafe {
                    gpu.brush.SetColor(&color);
                    gpu.context
                        .DrawGeometry(&geometry, &gpu.brush, stroke_width, style);
                }
            });
        }
    }

    /// 多边形填充（偶奇填充，对应 GDI 的射线法）。
    pub(super) fn fill_polygon(
        &mut self,
        points: &[(f32, f32)],
        color: D2D1_COLOR_F,
        clip: [i32; 4],
    ) {
        if points.len() < 3 {
            return;
        }
        self.clipped(clip, |gpu| {
            let Some(geometry) = gpu.path_from_points(points, true) else {
                return;
            };
            unsafe {
                gpu.brush.SetColor(&color);
                gpu.context.FillGeometry(&geometry, &gpu.brush, None);
            }
        });
    }

    /// 圆 / 扇形填充：`full` 为整圆，否则按 `start + span`（y 轴向下，顺时针为正）画扇形。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        start: f32,
        span: f32,
        full: bool,
        color: D2D1_COLOR_F,
        clip: [i32; 4],
    ) {
        if radius <= 0.0 {
            return;
        }
        self.clipped(clip, |gpu| unsafe {
            gpu.brush.SetColor(&color);
            if full {
                let ellipse = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: radius,
                    radiusY: radius,
                };
                gpu.context.FillEllipse(&ellipse, &gpu.brush);
                return;
            }
            if span <= 1e-4 {
                return;
            }
            let Some(geometry) = arc_geometry(gpu, cx, cy, radius, start, span, true) else {
                return;
            };
            gpu.context.FillGeometry(&geometry, &gpu.brush, None);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        start: f32,
        span: f32,
        full: bool,
        stroke_width: f32,
        color: D2D1_COLOR_F,
        clip: [i32; 4],
    ) {
        if radius <= 0.0 || stroke_width <= 0.0 {
            return;
        }
        if !self.ensure_stroke_styles() {
            return;
        }
        self.clipped(clip, |gpu| {
            let style = gpu.flat_cap.as_ref();
            unsafe {
                gpu.brush.SetColor(&color);
                if full {
                    let ellipse = D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: radius,
                        radiusY: radius,
                    };
                    gpu.context
                        .DrawEllipse(&ellipse, &gpu.brush, stroke_width, style);
                    return;
                }
                if span <= 1e-4 {
                    return;
                }
                let Some(geometry) = arc_geometry(gpu, cx, cy, radius, start, span, false) else {
                    return;
                };
                gpu.context
                    .DrawGeometry(&geometry, &gpu.brush, stroke_width, style);
            }
        });
    }

    /// 预栅格化 40×40 图标：缓存为预乘 BGRA D2D 位图，双线性缩放绘制。
    pub(super) fn draw_icon(&mut self, rect: [f32; 4], name: &str, alpha: f32, clip: [i32; 4]) {
        if alpha <= 0.0 || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        if !self.ensure_icon(name) {
            return;
        }
        self.clipped(clip, |gpu| {
            let Some(bitmap) = gpu.icons.get(name) else {
                return;
            };
            let destination = D2D_RECT_F {
                left: rect[0],
                top: rect[1],
                right: rect[0] + rect[2],
                bottom: rect[1] + rect[3],
            };
            unsafe {
                gpu.context.DrawBitmap(
                    bitmap,
                    Some(&destination),
                    alpha,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        });
    }

    fn ensure_icon(&mut self, name: &str) -> bool {
        if self.icons.contains_key(name) {
            return true;
        }
        let Some(data) = crate::police_status::upstream::icon_rgba(name) else {
            return false;
        };
        let mut pixels = vec![0u8; ICON_SIZE * ICON_SIZE * 4];
        for (source, target) in data.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
            // 上游图标是直通 RGBA；D2D 预乘位图需要预乘 BGRA。
            let alpha = source[3];
            target[0] = premultiply_u8(source[2], alpha);
            target[1] = premultiply_u8(source[1], alpha);
            target[2] = premultiply_u8(source[0], alpha);
            target[3] = alpha;
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        let created = unsafe {
            self.context.CreateBitmap(
                D2D_SIZE_U {
                    width: ICON_SIZE as u32,
                    height: ICON_SIZE as u32,
                },
                Some(pixels.as_ptr().cast()),
                (ICON_SIZE * 4) as u32,
                &props,
            )
        };
        match created {
            Ok(bitmap) => {
                self.icons.insert(name.to_owned(), bitmap);
                true
            }
            Err(error) => {
                self.record_fault(classify_device_fault(error.code().0));
                false
            }
        }
    }

    /// 经典文字（`Surface::text` / `lyric_text` / `music_note` / `plain_text`）的 GPU 实现。
    ///
    /// 布局用 DirectWrite 文本布局（与 `font_render::Engine::mask` 同一份布局缓存与样式），
    /// 文字原点沿用调用方已取整的物理像素。非 plain 文字的 1 像素描边/阴影环按原 GDI
    /// 采样权重（near / edge / close / ±2）在 D2D 最大混合图层里逐层叠加，最后整层按
    /// 原透明度做 source-over 合成；逐字显现（progress）按原分行公式裁成已播/未播（×174/255）。
    pub(super) fn draw_text(
        &mut self,
        engine: &Option<Rc<font_render::Engine>>,
        request: &GpuTextRequest<'_>,
    ) {
        if self.fault.is_some() {
            return;
        }
        let [b, g, r, opacity] = request.color;
        let bounds = request.bounds;
        if opacity == 0
            || request.text.is_empty()
            || bounds[0] >= bounds[2]
            || bounds[1] >= bounds[3]
        {
            return;
        }
        let Some(engine) = engine.as_ref() else {
            return;
        };
        let weights = crate::text_ring::ring_weights(request.size);
        let radius = if request.plain { 0 } else { weights.radius };
        let view = [0, 0, request.view[0], request.view[1]];
        let clip = intersect(
            request.clip.unwrap_or(view),
            request.output_clip.unwrap_or(view),
        );
        let [clip_top, clip_bottom] = request.text_clip.unwrap_or([0, request.canvas[1]]);
        let left = (bounds[0] - radius).max(0).max(clip[0]);
        let top = (bounds[1] - radius).max(0).max(clip_top).max(clip[1]);
        let right = (bounds[2] + radius).min(request.canvas[0]).min(clip[2]);
        let bottom = (bounds[3] + radius)
            .min(request.canvas[1])
            .min(clip_bottom)
            .min(clip[3]);
        if left >= right || top >= bottom {
            return;
        }
        let style = font_render::Style {
            family: request.family,
            size: request.size,
            bold: request.bold,
            italic: request.italic,
            spacing: request.spacing,
            latin_split: request.latin_split,
        };
        let Some(layout) = engine.gpu_layout(
            request.text,
            [bounds[2] - bounds[0], bounds[3] - bounds[1]],
            style,
            request.flags,
            true,
        ) else {
            return;
        };
        let origin = D2D_POINT_2F {
            x: bounds[0] as f32,
            y: bounds[1] as f32,
        };
        // 行数用排版给出的真实行数：文本被截断成几行，逐字进度就按几行摊算，
        // 不再靠「可用高度 ÷ 行高」反推。GDI 侧用的是同一份口径。
        let (line_height, lines) = match font_render::layout_rows(&layout) {
            Some((height, count)) if request.flags & SINGLE == 0 => (height, count),
            _ => (bounds[3] - bounds[1], 1),
        };
        // 逐字切点用的字形簇边界（每行一组，相对布局原点）；拿不到时退回线性切点。
        let glyph_edges = if request.progress.is_some() {
            font_render::line_cluster_edges(&layout, request.text.len()).unwrap_or_default()
        } else {
            Vec::new()
        };
        if request.plain {
            if request.progress.is_none() {
                self.draw_plain_clipped(
                    &layout,
                    origin,
                    [b, g, r],
                    opacity,
                    [left, top, right, bottom],
                );
                return;
            }
            self.draw_plain_progress(
                &layout,
                origin,
                [b, g, r],
                opacity,
                request.progress,
                line_height,
                lines,
                bounds,
                [left, top, right, bottom],
                &glyph_edges,
            );
            return;
        }
        let near = weights.near;
        let edge = weights.edge;
        let close = weights.close;
        // 没有逐字进度时整块一次画完，不按行分带（多行换行时平均行高可能切到字形）。
        let Some(progress) = request.progress else {
            self.draw_text_ring(
                &layout,
                origin,
                [b, g, r],
                radius,
                near,
                edge,
                close,
                opacity,
                [left, top, right, bottom],
            );
            return;
        };
        for line in 0..lines {
            let band_top = (bounds[1] + line * line_height).max(top);
            let band_bottom = (bounds[1] + (line + 1) * line_height)
                .min(bounds[3])
                .min(bottom);
            if band_top >= band_bottom {
                continue;
            }
            let cut = snapped_cut(bounds[0], bounds[2], progress, lines, line, &glyph_edges);
            let played = opacity;
            let unplayed = premultiply_u8(opacity, 174);
            let played_clip = [left, band_top, cut.min(right), band_bottom];
            if played_clip[0] < played_clip[2] {
                self.draw_text_ring(
                    &layout,
                    origin,
                    [b, g, r],
                    radius,
                    near,
                    edge,
                    close,
                    played,
                    played_clip,
                );
            }
            let unplayed_clip = [cut.max(left), band_top, right, band_bottom];
            if unplayed_clip[0] < unplayed_clip[2] {
                self.draw_text_ring(
                    &layout,
                    origin,
                    [b, g, r],
                    radius,
                    near,
                    edge,
                    close,
                    unplayed,
                    unplayed_clip,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_plain_progress(
        &mut self,
        layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout,
        origin: D2D_POINT_2F,
        [b, g, r]: [u8; 3],
        opacity: u8,
        progress: Option<u8>,
        line_height: i32,
        lines: i32,
        bounds: [i32; 4],
        dirty: [i32; 4],
        glyph_edges: &[Vec<f32>],
    ) {
        for line in 0..lines {
            let band_top = (bounds[1] + line * line_height).max(dirty[1]);
            let band_bottom = (bounds[1] + (line + 1) * line_height)
                .min(bounds[3])
                .min(dirty[3]);
            if band_top >= band_bottom {
                continue;
            }
            let (cut, played, unplayed) = match progress {
                Some(progress) => (
                    snapped_cut(bounds[0], bounds[2], progress, lines, line, glyph_edges),
                    opacity,
                    premultiply_u8(opacity, 174),
                ),
                None => (dirty[2], opacity, opacity),
            };
            let played_clip = [dirty[0], band_top, cut.min(dirty[2]), band_bottom];
            if played_clip[0] < played_clip[2] {
                self.draw_plain_clipped(layout, origin, [b, g, r], played, played_clip);
            }
            if progress.is_some() {
                let unplayed_clip = [cut.max(dirty[0]), band_top, dirty[2], band_bottom];
                if unplayed_clip[0] < unplayed_clip[2] {
                    self.draw_plain_clipped(layout, origin, [b, g, r], unplayed, unplayed_clip);
                }
            }
        }
    }

    fn draw_plain_clipped(
        &mut self,
        layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout,
        origin: D2D_POINT_2F,
        [b, g, r]: [u8; 3],
        opacity: u8,
        clip: [i32; 4],
    ) {
        if opacity == 0 {
            return;
        }
        let color = D2D1_COLOR_F {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(opacity) / 255.0,
        };
        self.clipped(clip, |gpu| unsafe {
            gpu.brush.SetColor(&color);
            gpu.context
                .DrawTextLayout(origin, layout, &gpu.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        });
    }

    /// 经典描边文字：整层最大混合（主字形 + 环采样），再用图层透明度一次合成。
    ///
    /// 最大混合在这里不是「把字加粗」：GDI 侧逐像素算的是
    /// `ring = max(字形覆盖率, 各方向邻域采样 × 权重)`，而 D2D 的 MAX 图层
    /// 在 alpha 通道上得到的正是同一个 `max`——主字形是一层（权重 1），各方向
    /// 的暗色偏移副本是另一层（权重 near / edge / close），逐通道取最大值后
    /// alpha 就是 `ring`。颜色通道上 GPU 取的是
    /// `max(正文色 × 覆盖率, 9/255 × 邻域采样)`，只可能比 GDI 的
    /// `正文色 × 覆盖率 + (ring - 覆盖率) × 9/255` 更暗，不会更亮。
    /// 两套口径的等价关系由 `crate::text_ring` 的单元测试逐值比对。
    #[allow(clippy::too_many_arguments)]
    fn draw_text_ring(
        &mut self,
        layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout,
        origin: D2D_POINT_2F,
        [b, g, r]: [u8; 3],
        radius: i32,
        near: u8,
        edge: u8,
        close: u8,
        opacity: u8,
        clip: [i32; 4],
    ) {
        if opacity == 0 {
            return;
        }
        let canvas = [0, 0, self.buffer[0], self.buffer[1]];
        let clip = intersect(clip, canvas);
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return;
        }
        if self.layer.is_none() {
            let created = unsafe { self.context.CreateLayer(None) };
            match created {
                Ok(layer) => self.layer = Some(layer),
                Err(error) => {
                    self.record_fault(classify_device_fault(error.code().0));
                    return;
                }
            }
        }
        if !self.ensure_draw() {
            return;
        }
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        let clip_rect = device_rect(clip);
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: clip_rect,
            geometricMask: ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_ALIASED,
            maskTransform: Matrix3x2::identity(),
            opacity: f32::from(opacity) / 255.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.context
                .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_ALIASED);
            self.context.PushLayer(&params, layer);
            // MAX：对每个像素取所有环采样层的最大值，等价于原 GDI 的 max(fill, w_i * 相邻采样)。
            // 仅在图层内部生效，PopLayer 前切回 SOURCE_OVER。
            self.context.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_MAX);
            let main = D2D1_COLOR_F {
                r: f32::from(r) / 255.0,
                g: f32::from(g) / 255.0,
                b: f32::from(b) / 255.0,
                a: 1.0,
            };
            self.brush.SetColor(&main);
            self.context
                .DrawTextLayout(origin, layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            let mut ring: Vec<(i32, i32, u8)> = Vec::new();
            let mut add = |dx: i32, dy: i32, weight: u8| {
                if weight == 0 {
                    return;
                }
                if let Some(entry) = ring.iter_mut().find(|(x, y, _)| *x == dx && *y == dy) {
                    entry.2 = entry.2.max(weight);
                } else {
                    ring.push((dx, dy, weight));
                }
            };
            add(1, 0, near);
            add(-1, 0, near);
            add(0, 1, near);
            add(0, -1, near);
            add(radius, 0, edge);
            add(-radius, 0, edge);
            add(0, radius, edge);
            add(0, -radius, edge);
            add(1, 1, close);
            add(1, -1, close);
            add(-1, 1, close);
            add(-1, -1, close);
            if radius > 2 {
                add(2, 0, 255);
                add(-2, 0, 255);
                add(0, 2, 255);
                add(0, -2, 255);
            }
            // 原 GDI 环的暗色增量是 (ring - fill) * 9 / 255；最大混合下用 9/255 灰、
            // alpha = 采样权重，得到 ring * 9/255 的暗边与 ring 的覆盖率。
            let shade = 9.0 / 255.0;
            for (dx, dy, weight) in ring {
                let ring_color = D2D1_COLOR_F {
                    r: shade,
                    g: shade,
                    b: shade,
                    a: f32::from(weight) / 255.0,
                };
                self.brush.SetColor(&ring_color);
                let offset = D2D_POINT_2F {
                    x: origin.x + dx as f32,
                    y: origin.y + dy as f32,
                };
                self.context.DrawTextLayout(
                    offset,
                    layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
            self.context
                .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            self.context.PopLayer();
            self.context.PopAxisAlignedClip();
        }
    }

    /// 带多层软阴影的纯色文字（上游警频字幕条）：每个 tap 用同一布局按偏移+透明度绘制，
    /// 与 GDI 侧 16 层烘焙位图的逐层 source-over 叠加一致，最后叠正文。
    pub(super) fn draw_shadowed_text(
        &mut self,
        engine: &Option<Rc<font_render::Engine>>,
        request: &GpuShadowRequest<'_>,
    ) {
        if self.fault.is_some() {
            return;
        }
        let [b, g, r, opacity] = request.color;
        let bounds = request.bounds;
        if opacity == 0
            || request.text.is_empty()
            || request.taps.is_empty()
            || bounds[0] >= bounds[2]
            || bounds[1] >= bounds[3]
        {
            return;
        }
        let Some(engine) = engine.as_ref() else {
            return;
        };
        let view = [0, 0, request.view[0], request.view[1]];
        let rect_clip = intersect(
            request.clip.unwrap_or(view),
            request.output_clip.unwrap_or(view),
        );
        let [clip_top, clip_bottom] = request.text_clip.unwrap_or([0, request.canvas[1]]);
        let left = bounds[0].max(0).max(rect_clip[0]);
        let top = bounds[1].max(0).max(clip_top).max(rect_clip[1]);
        let right = bounds[2].min(request.canvas[0]).min(rect_clip[2]);
        let bottom = bounds[3]
            .min(request.canvas[1])
            .min(clip_bottom)
            .min(rect_clip[3]);
        if left >= right || top >= bottom {
            return;
        }
        let style = font_render::Style {
            family: request.family,
            size: request.size,
            bold: request.bold,
            italic: request.italic,
            spacing: request.spacing,
            latin_split: request.latin_split,
        };
        let Some(layout) = engine.gpu_layout(
            request.text,
            [bounds[2] - bounds[0], bounds[3] - bounds[1]],
            style,
            request.flags,
            true,
        ) else {
            return;
        };
        let (pad_x, pad_y) = request.taps.iter().fold((0, 0), |(px, py), &(dx, dy, _)| {
            (px.max(dx.abs()), py.max(dy.abs()))
        });
        let region = [
            (left - pad_x).max(0).max(rect_clip[0]),
            (top - pad_y).max(0).max(clip_top).max(rect_clip[1]),
            (right + pad_x).min(request.canvas[0]).min(rect_clip[2]),
            (bottom + pad_y)
                .min(request.canvas[1])
                .min(clip_bottom)
                .min(rect_clip[3]),
        ];
        let origin = D2D_POINT_2F {
            x: bounds[0] as f32,
            y: bounds[1] as f32,
        };
        if region[0] < region[2] && region[1] < region[3] {
            // shadow 参数是 [b, g, r]；D2D 用直通 RGB。
            let shadow = [
                f32::from(request.shadow[2]) / 255.0,
                f32::from(request.shadow[1]) / 255.0,
                f32::from(request.shadow[0]) / 255.0,
            ];
            for &(dx, dy, alpha) in request.taps {
                if alpha == 0 {
                    continue;
                }
                let color = D2D1_COLOR_F {
                    r: shadow[0],
                    g: shadow[1],
                    b: shadow[2],
                    a: f32::from(alpha) / 255.0,
                };
                self.clipped(region, |gpu| unsafe {
                    gpu.brush.SetColor(&color);
                    gpu.context.DrawTextLayout(
                        D2D_POINT_2F {
                            x: origin.x + dx as f32,
                            y: origin.y + dy as f32,
                        },
                        &layout,
                        &gpu.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                });
            }
        }
        // 正文：与 `plain_text` 同一口径（无描边，整块裁剪到正文区域）。
        self.draw_plain_clipped(
            &layout,
            origin,
            [b, g, r],
            opacity,
            [left, top, right, bottom],
        );
    }
}

impl Drop for GpuSurface {
    fn drop(&mut self) {
        // 释放顺序：先 EndDraw，再 SetTarget(None)，然后释放位图，最后断开
        // 视觉树与合成目标的引用（与 ResizeBuffers 的纪律一致）。
        self.release_composition();
    }
}

fn arc_geometry(
    gpu: &GpuSurface,
    cx: f32,
    cy: f32,
    radius: f32,
    start: f32,
    span: f32,
    pie: bool,
) -> Option<ID2D1PathGeometry> {
    let start_point = D2D_POINT_2F {
        x: cx + radius * start.cos(),
        y: cy + radius * start.sin(),
    };
    let end_angle = start + span;
    let end_point = D2D_POINT_2F {
        x: cx + radius * end_angle.cos(),
        y: cy + radius * end_angle.sin(),
    };
    unsafe {
        let geometry = gpu.device.d2d_factory.CreatePathGeometry().ok()?;
        let sink = geometry.Open().ok()?;
        sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
        let first = if pie {
            D2D_POINT_2F { x: cx, y: cy }
        } else {
            start_point
        };
        sink.BeginFigure(first, D2D1_FIGURE_BEGIN_FILLED);
        if pie {
            sink.AddLine(start_point);
        }
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: end_point,
            size: D2D_SIZE_F {
                width: radius,
                height: radius,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if span > std::f32::consts::PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(if pie {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        });
        sink.Close().ok()?;
        Some(geometry)
    }
}

fn device_rect([left, top, right, bottom]: [i32; 4]) -> D2D_RECT_F {
    D2D_RECT_F {
        left: left as f32,
        top: top as f32,
        right: right as f32,
        bottom: bottom as f32,
    }
}

fn bgra_color([b, g, r, a]: [u8; 4]) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    }
}

/// 上游 `Color`（0–1 直通）+ 乘系数，量化到 8 位后转 D2D 直通色，与 GDI 侧 `bgr`/`alpha_byte` 对齐。
fn upstream_color(color: Color, alpha: f32) -> D2D1_COLOR_F {
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() / 255.0;
    D2D1_COLOR_F {
        r: byte(color.r),
        g: byte(color.g),
        b: byte(color.b),
        a: f32::from(alpha_byte(color.a * alpha)) / 255.0,
    }
}

fn premultiply_u8(value: u8, alpha: u8) -> u8 {
    (u16::from(value) * u16::from(alpha) / 255) as u8
}

/// 逐字切点：把按行摊算的进度吸附到该行字形簇边界（绝对 x 坐标）。
///
/// `glyph_edges` 是 `font_render::line_cluster_edges` 给出的相对布局原点坐标；
/// 加上 `left`（布局原点）后交给 `lyric_layout::snapped_row_cut` 做纯逻辑吸附。
fn snapped_cut(
    left: i32,
    right: i32,
    progress: u8,
    rows: i32,
    row: i32,
    glyph_edges: &[Vec<f32>],
) -> i32 {
    let edges = glyph_edges
        .get(row as usize)
        .map(|edges| {
            edges
                .iter()
                .map(|&x| left + x.round() as i32)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    crate::lyric_layout::snapped_row_cut(left, right, progress, rows, row, &edges)
}

/// 送给 GPU 经典文字绘制的一次请求；所有几何量都已按调用方口径换算成物理像素。
pub(super) struct GpuTextRequest<'a> {
    pub text: &'a [u16],
    pub bounds: [i32; 4],
    pub size: i32,
    pub bold: bool,
    pub family: &'a str,
    pub italic: bool,
    pub latin_split: bool,
    pub spacing: i32,
    pub flags: u32,
    /// [b, g, r, opacity]
    pub color: [u8; 4],
    pub progress: Option<u8>,
    pub plain: bool,
    pub view: [i32; 2],
    pub canvas: [i32; 2],
    pub clip: Option<[i32; 4]>,
    pub output_clip: Option<[i32; 4]>,
    pub text_clip: Option<[i32; 2]>,
}

/// 送给 GPU 阴影文字绘制的一次请求（上游警频字幕条）。
pub(super) struct GpuShadowRequest<'a> {
    pub text: &'a [u16],
    pub bounds: [i32; 4],
    pub size: i32,
    pub bold: bool,
    pub flags: u32,
    /// [b, g, r, opacity]
    pub color: [u8; 4],
    pub taps: &'a [(i32, i32, u8)],
    /// [b, g, r]
    pub shadow: [u8; 3],
    pub family: &'a str,
    pub italic: bool,
    pub latin_split: bool,
    pub spacing: i32,
    pub view: [i32; 2],
    pub canvas: [i32; 2],
    pub clip: Option<[i32; 4]>,
    pub output_clip: Option<[i32; 4]>,
    pub text_clip: Option<[i32; 2]>,
}

/// 把上游 `Element` 描述层画到 GPU 表面；等价于 GDI 侧的 `SurfacePainter`。
pub(super) fn paint_elements(
    surface: &mut Surface,
    elements: &[Element],
    scale: f32,
    size: [i32; 2],
    caption_fonts: bool,
) {
    if surface.gpu_mut().is_none() {
        return;
    }
    surface.set_clip_rect(Some([0, 0, size[0], size[1]]));
    {
        let mut painter = D2DPainter {
            surface,
            scale,
            clip_stack: vec![[0, 0, size[0], size[1]]],
            caption_fonts,
        };
        painter.draw(elements);
    }
    surface.set_clip_rect(None);
}

/// 上游 `Element` 的 Direct2D 绘制器（与 `overlay::SurfacePainter` 一一对应）。
struct D2DPainter<'a> {
    surface: &'a mut Surface,
    scale: f32,
    clip_stack: Vec<[i32; 4]>,
    caption_fonts: bool,
}

impl D2DPainter<'_> {
    fn current_clip(&self) -> [i32; 4] {
        *self
            .clip_stack
            .last()
            .unwrap_or(&[0, 0, self.surface.size()[0], self.surface.size()[1]])
    }

    fn shape_clip(&self) -> [i32; 4] {
        let clip = self.current_clip();
        match self.surface.frame_clip() {
            Some(output) => intersect(clip, output),
            None => clip,
        }
    }

    fn apply_clip(&mut self) {
        self.surface.set_clip_rect(Some(self.current_clip()));
    }

    fn solid_rect(&mut self, rect: Rect, color: Color) {
        let total = color.a;
        if total <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let bounds = rect_to_device(rect, self.scale);
        let [b, g, r] = bgr(color);
        let clip = self.shape_clip();
        if let Some(gpu) = self.surface.gpu_mut() {
            gpu.fill(bounds, [b, g, r, alpha_byte(total)], Some(clip));
        }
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

    /// 带多层软阴影的文字：与 `SurfacePainter::shadowed_text` 同样的几何与降级口径，
    /// 文字本身交给 `Surface::shadowed_text` 的 GPU 实现（16 层 tap 逐一叠加）。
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
            self.surface
                .set_latin_split(!crate::police_status::upstream::has_cjk(&run.text));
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
            crate::police_status::upstream::Align::Left => run.rect.x,
            crate::police_status::upstream::Align::Center => {
                run.rect.x + (run.rect.w - width) * 0.5
            }
            crate::police_status::upstream::Align::Right => run.rect.right() - width,
        };
        let x = ((base_x + run.offset_x) * scale).round() as i32;
        let y = (run.rect.y * scale).round() as i32;
        let h = (run.rect.h * scale).round().max(size as f32) as i32;
        let flags = LEFT
            | SINGLE
            | if run.valign == VAlign::Middle {
                MIDDLE
            } else {
                0
            };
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

impl Painter for D2DPainter<'_> {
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
            } else if fill.a > 0.0 && rect.w > 0.0 && rect.h > 0.0 {
                let scale = self.scale;
                let clip = self.shape_clip();
                let color = upstream_color(fill, 1.0);
                let left = rect.x * scale;
                let top = rect.y * scale;
                let right = rect.right() * scale;
                let bottom = rect.bottom() * scale;
                if let Some(gpu) = self.surface.gpu_mut() {
                    gpu.fill_rounded(left, top, right, bottom, radius * scale, color, clip);
                }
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
                if stroke.color.a <= 0.0 {
                    return;
                }
                let points = rounded_rect_outline(stroke_rect, stroke_radius);
                for path in dash_subpaths(&points, dash, gap, true) {
                    if path.len() >= 2 {
                        let scale = self.scale;
                        let scaled: Vec<(f32, f32)> =
                            path.iter().map(|&(x, y)| (x * scale, y * scale)).collect();
                        let half = (stroke.width * scale * 0.5).max(0.25);
                        let clip = self.shape_clip();
                        let color = upstream_color(stroke.color, 1.0);
                        if let Some(gpu) = self.surface.gpu_mut() {
                            gpu.stroke_polyline(&scaled, false, half * 2.0, color, clip, false);
                        }
                    }
                }
            } else if stroke.color.a > 0.0 && stroke_rect.w > 0.0 && stroke_rect.h > 0.0 {
                let scale = self.scale;
                let clip = self.shape_clip();
                let color = upstream_color(stroke.color, 1.0);
                let half = (stroke.width * scale * 0.5).max(0.5);
                let left = stroke_rect.x * scale;
                let top = stroke_rect.y * scale;
                let right = stroke_rect.right() * scale;
                let bottom = stroke_rect.bottom() * scale;
                if let Some(gpu) = self.surface.gpu_mut() {
                    gpu.stroke_rounded(
                        left,
                        top,
                        right,
                        bottom,
                        stroke_radius * scale,
                        half * 2.0,
                        color,
                        clip,
                    );
                }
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
        let total = color.a * alpha;
        if total <= 0.0 || points.len() < 2 {
            return;
        }
        let scale = self.scale;
        let scaled: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let half = (width * scale * 0.5).max(0.25);
        let final_closed = closed && points.len() > 2;
        let clip = self.shape_clip();
        let color = upstream_color(color, alpha);
        if let Some(gpu) = self.surface.gpu_mut() {
            gpu.stroke_polyline(&scaled, final_closed, half * 2.0, color, clip, true);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], color: Color, alpha: f32) {
        let total = color.a * alpha;
        if total <= 0.0 || points.len() < 3 {
            return;
        }
        let scale = self.scale;
        let scaled: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let clip = self.shape_clip();
        let color = upstream_color(color, alpha);
        if let Some(gpu) = self.surface.gpu_mut() {
            gpu.fill_polygon(&scaled, color, clip);
        }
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
        if let Some(fill) = fill {
            let total = fill.a * alpha;
            if total > 0.0 {
                let clip = self.shape_clip();
                let color = upstream_color(fill, alpha);
                if let Some(gpu) = self.surface.gpu_mut() {
                    gpu.fill_circle(dcx, dcy, dr, start, span, full, color, clip);
                }
            }
        }
        if let Some(stroke) = stroke {
            let total = stroke.color.a * alpha;
            if total > 0.0 {
                let half = (stroke.width * scale * 0.5).max(0.5);
                let clip = self.shape_clip();
                let color = upstream_color(stroke.color, alpha);
                if let Some(gpu) = self.surface.gpu_mut() {
                    gpu.stroke_circle(dcx, dcy, dr, start, span, full, half * 2.0, color, clip);
                }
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
            self.surface
                .set_latin_split(!crate::police_status::upstream::has_cjk(&run.text));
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
            crate::police_status::upstream::Align::Left => run.rect.x,
            crate::police_status::upstream::Align::Center => {
                run.rect.x + (run.rect.w - width) * 0.5
            }
            crate::police_status::upstream::Align::Right => run.rect.right() - width,
        };
        let x = ((base_x + run.offset_x) * scale).round() as i32;
        let y = (run.rect.y * scale).round() as i32;
        let h = (run.rect.h * scale).round().max(size as f32) as i32;
        let flags = LEFT
            | SINGLE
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
        if alpha <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        if crate::police_status::upstream::icon_rgba(name).is_none() {
            return;
        }
        let scale = self.scale;
        let left = rect.x * scale;
        let top = rect.y * scale;
        let width = rect.w * scale;
        let height = rect.h * scale;
        let clip = self.shape_clip();
        if let Some(gpu) = self.surface.gpu_mut() {
            gpu.draw_icon([left, top, width, height], name, alpha, clip);
        }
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
