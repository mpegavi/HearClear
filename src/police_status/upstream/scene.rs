//! 与平台无关的绘制指令。Windows 端用 `Surface` 适配，测试端用记录器。

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        }
    }

    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Self {
            a: (self.a * a.clamp(0.0, 1.0)).clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn scale_rgb(self, level: f32) -> Self {
        Self {
            r: (self.r * level).clamp(0.0, 1.0),
            g: (self.g * level).clamp(0.0, 1.0),
            b: (self.b * level).clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn inset(&self, amount: f32) -> Self {
        Self::new(
            self.x + amount,
            self.y + amount,
            (self.w - 2.0 * amount).max(0.0),
            (self.h - 2.0 * amount).max(0.0),
        )
    }

    pub fn clipped(&self, other: &Rect) -> Rect {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Weight {
    Regular,
    Medium,
    DemiBold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VAlign {
    Top,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Stroke {
    pub color: Color,
    pub width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextRun {
    pub rect: Rect,
    pub text: String,
    pub size: f32,
    pub weight: Weight,
    pub color: Color,
    pub align: Align,
    pub valign: VAlign,
    /// 文字滚动时的水平偏移（像素，设计坐标）；0 表示普通文本。
    pub offset_x: f32,
    pub clip: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Element {
    RoundRect {
        rect: Rect,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Stroke>,
        dash: Option<(f32, f32)>,
    },
    Rect {
        rect: Rect,
        color: Color,
    },
    Polyline {
        points: Vec<(f32, f32)>,
        color: Color,
        width: f32,
        closed: bool,
        alpha: f32,
    },
    Polygon {
        points: Vec<(f32, f32)>,
        color: Color,
        alpha: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Stroke>,
        alpha: f32,
        start_angle: f32,
        end_angle: f32,
    },
    Text(TextRun),
    /// 预栅格化上游图标（`icons.rs`），`rect` 为设计坐标下的正方形区域。
    Image {
        rect: Rect,
        name: &'static str,
        alpha: f32,
    },
    PushClip(Rect),
    PopClip,
}

/// 文本测量接口。Windows 实现包一层 `Surface::measure`。
pub(crate) trait Metrics {
    fn advance(&self, text: &str, size: f32, weight: Weight) -> f32;
    fn line_height(&self, size: f32, weight: Weight) -> f32;

    /// 上游 `captionFont` 的字体回退：含中文用状态卡字体行高，
    /// 纯西文用 Roboto Condensed 行高。
    fn line_height_for(&self, _text: &str, size: f32, weight: Weight) -> f32 {
        self.line_height(size, weight)
    }

    /// 上游原文行与正文一样按 `captionFont(text)` 选字体，因此行高也随文本语言变化。
    fn source_line_height(&self, text: &str, size: f32, weight: Weight) -> f32 {
        self.line_height_for(text, size, weight)
    }
}

/// 绘制适配器接口，坐标均为设计坐标（1080p 基准）。
pub(crate) trait Painter {
    fn round_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Stroke>,
        dash: Option<(f32, f32)>,
    );
    fn rect(&mut self, rect: Rect, color: Color);
    fn polyline(
        &mut self,
        points: &[(f32, f32)],
        color: Color,
        width: f32,
        closed: bool,
        alpha: f32,
    );
    fn polygon(&mut self, points: &[(f32, f32)], color: Color, alpha: f32);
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
    );
    fn text(&mut self, run: &TextRun);
    fn image(&mut self, rect: Rect, name: &str, alpha: f32);
    fn push_clip(&mut self, rect: Rect);
    fn pop_clip(&mut self);
}
