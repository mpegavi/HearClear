//! Windows 上的真实 HUD 预览：用 `PreviewPainter` 把样板字幕画进 32bpp DIB，
//! 读回 RGBA 字节交给前端画到预览画布上。
//!
//! `PreviewPainter` 与字体引擎都是线程绑定的（D2D 单线程工厂 + thread_local 字体
//! 引擎），所以所有绘制都放在一个专用线程里；调用方通过 channel 发请求、等答复。
//! 其它平台没有这套渲染器，由前端显示几何框。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;

use hearclear::hud_layout::{HudLayout, HudPanel, Module};
use hearclear::Settings;

/// 一次预览渲染的结果：rgba 像素 + 每个模块「可显示 N 行」读数（警情卡不适用）。
pub struct Frame {
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
    pub lines: serde_json::Value,
}

struct Request {
    settings: Settings,
    layout: Option<HudLayout>,
    width: i32,
    height: i32,
    /// 留出透明底（前端自己铺背景图/网格）：不清底色、回传直通 alpha。
    transparent: bool,
    /// 当前选中的模块键：画在最上层（重叠时选中项的文字不被别的模块盖住）。
    selected: Option<String>,
    /// 拖动中：请求按节流方式重排，且前端用较低分辨率换更快的同步帧。
    dragging: bool,
    reply: Sender<Result<Frame, String>>,
}

/// 预览渲染线程的入口。第一次渲染时按程序目录初始化字体并创建绘制器。
static WORKER: OnceLock<Sender<Request>> = OnceLock::new();

fn worker(directory: &Path) -> Result<&'static Sender<Request>, String> {
    Ok(WORKER.get_or_init(|| spawn_worker(directory.to_path_buf())))
}

fn spawn_worker(directory: PathBuf) -> Sender<Request> {
    let (sender, receiver) = mpsc::channel::<Request>();
    let _ = std::thread::Builder::new()
        .name("hearclear-preview".into())
        .spawn(move || {
            #[cfg(windows)]
            let mut painter = {
                // 字体引擎是 thread_local：先在这个线程上初始化，之后才画得出内置字体。
                hearclear::initialize_hud_fonts(&directory);
                hearclear::PreviewPainter::default()
            };
            #[cfg(not(windows))]
            let _ = &directory;
            while let Ok(request) = receiver.recv() {
                #[cfg(windows)]
                let result = render_frame(&mut painter, &request);
                #[cfg(not(windows))]
                let result = Err("真实 HUD 预览只在 Windows 上可用。".to_owned());
                let _ = request.reply.send(result);
            }
        });
    sender
}

/// 请求渲染一帧。`width`/`height` 是画布位图的像素尺寸（16:9）。
#[allow(clippy::too_many_arguments)]
pub fn render(
    directory: &Path,
    settings: Settings,
    layout: Option<HudLayout>,
    width: i32,
    height: i32,
    transparent: bool,
    selected: Option<String>,
    dragging: bool,
) -> Result<Frame, String> {
    let sender = worker(directory)?;
    let (reply, receiver) = mpsc::channel();
    sender
        .send(Request {
            settings,
            layout,
            width,
            height,
            transparent,
            selected,
            dragging,
            reply,
        })
        .map_err(|_| "预览渲染线程已退出。".to_owned())?;
    receiver
        .recv()
        .map_err(|_| "预览渲染失败。".to_owned())?
}

#[cfg(windows)]
fn render_frame(
    painter: &mut hearclear::PreviewPainter,
    request: &Request,
) -> Result<Frame, String> {
    use std::ffi::c_void;

    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };

    // 预览帧按画布的设备像素渲染（高分屏不再放大发糊），上限放到 4K。
    let width = request.width.clamp(160, 3840);
    let height = request.height.clamp(90, 2160);
    let settings = &request.settings;
    let layout = request.layout.as_ref();
    let lyrics_mode = settings.subtitle_styles.lyrics_mode(layout);

    unsafe {
        let dc = CreateCompatibleDC(0);
        if dc == 0 {
            return Err("无法创建预览画布。".to_owned());
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // 顶向下，读回时行序和画面一致
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, 0, 0);
        if bitmap == 0 || bits.is_null() {
            DeleteDC(dc);
            return Err("无法创建预览位图。".to_owned());
        }
        let previous = SelectObject(dc, bitmap);

        // 透明底：清零成透明黑，让画上去的 HUD 自行带 alpha（前端再铺背景）；
        // 否则整块填成不透明底色（#1b2127，BGRA）。
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
        if request.transparent {
            pixels.fill(0);
        } else {
            for px in pixels.chunks_exact_mut(4) {
                px[0] = 0x27;
                px[1] = 0x21;
                px[2] = 0x1b;
                px[3] = 0xff;
            }
        }

        let scale = f64::from(width) / 1920.0;
        let preview_scale = (f64::from(width) / 1920.0)
            .min(f64::from(height) / 1080.0) as f32;
        let mut lines = serde_json::Map::new();

        if request.dragging {
            painter.begin_drag();
        } else {
            painter.end_drag();
        }
        let mut prepared: Vec<(Module, [i32; 4], HudPanel)> =
            Vec::with_capacity(Module::ALL.len());
        for module in Module::ALL {
            let device = HudPanel::place(module, [1920, 1080], settings, layout);
            let [x, y, w, h] = device.bounds;
            let left = (f64::from(x) * scale).round() as i32;
            let top = (f64::from(y) * scale).round() as i32;
            let box_width = ((f64::from(x + w) * scale).round() as i32 - left).max(1);
            let box_height = ((f64::from(y + h) * scale).round() as i32 - top).max(1);
            let mut panel = device;
            panel.set_preview_geometry([box_width, box_height], preview_scale, lyrics_mode);
            let count = painter.caption_lines(module, &panel, settings, layout);
            lines.insert(
                module_key(module).to_owned(),
                match count {
                    Some(count) => serde_json::json!(count),
                    None => serde_json::Value::Null,
                },
            );
            prepared.push((module, [left, top, box_width, box_height], panel));
        }
        // 选中的模块最后画（最上层）：模块重叠时选它就能看到自己的内容。
        let mut order: Vec<Module> = Module::ALL.to_vec();
        if let Some(selected) = request
            .selected
            .as_deref()
            .and_then(|key| Module::ALL.into_iter().find(|module| module_key(*module) == key))
        {
            order.retain(|module| *module != selected);
            order.push(selected);
        }
        for module in order {
            if let Some((_, rect, panel)) = prepared.iter().find(|(item, _, _)| *item == module) {
                painter.draw(
                    dc,
                    module,
                    *rect,
                    *panel,
                    settings,
                    layout,
                    preview_scale,
                );
            }
        }

        // 先把像素拷出来再释放位图（DeleteObject 之后 bits 就失效了）。
        let mut rgba = pixels.to_vec();
        SelectObject(dc, previous);
        DeleteObject(bitmap);
        DeleteDC(dc);

        if request.transparent {
            // DIB 里是预乘 BGRA：还原成直通 RGBA（ImageData 口径）。全透明像素留 0。
            for px in rgba.chunks_exact_mut(4) {
                let alpha = px[3];
                if alpha == 0 {
                    px.fill(0);
                } else if alpha < 255 {
                    let straight = |c: u8| {
                        ((u32::from(c) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
                    };
                    px[0] = straight(px[0]);
                    px[1] = straight(px[1]);
                    px[2] = straight(px[2]);
                }
                px.swap(0, 2);
            }
        } else {
            // BGRA → RGBA（保留不透明底色，alpha 恒为 255）。
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        Ok(Frame {
            width,
            height,
            rgba,
            lines: serde_json::Value::Object(lines),
        })
    }
}

fn module_key(module: Module) -> &'static str {
    match module {
        Module::Dialogue => "dialogue",
        Module::Lyrics => "lyrics",
        Module::Npc => "npc",
        Module::PoliceRadio => "policeRadio",
        Module::PoliceStatus => "policeStatus",
    }
}
