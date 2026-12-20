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

/// 软阴影的一层采样：设计像素下的偏移与相对不透明度（上游 16 层 tap）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ShadowTap {
    pub dx: f32,
    pub dy: f32,
    pub alpha: f32,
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
    /// 带多层软阴影的文字（上游警频字幕条：8 个角度 × 2 个半径 = 16 层黑色
    /// tap）。绘制层把 16 层烘焙成一张位图再与正文一次合成，观感与逐层叠画一致。
    ShadowedText {
        run: TextRun,
        taps: Vec<ShadowTap>,
        shadow: Color,
    },
    /// 预栅格化上游图标（`icons.rs`），`rect` 为设计坐标下的正方形区域。
    Image {
        rect: Rect,
        name: &'static str,
        alpha: f32,
    },
    PushClip(Rect),
    PopClip,
}

/// 上游样式里各类文字的基准字号类别。默认值就是上游 2.2.5.9 的像素字号；
/// 设置界面里填了字号时由 `UpstreamLook` 覆盖，布局与绘制都从 `Metrics::px`
/// 取同一个数，避免「字变大了、卡片格子没变」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Px {
    Headline,
    Heading,
    Body,
    Support,
    Meta,
    Age,
    Caption,
    Label,
    Source,
}

impl Px {
    pub(crate) const fn default_size(self) -> f32 {
        match self {
            Self::Headline => 20.0,
            Self::Heading => 17.0,
            Self::Body => 18.0,
            Self::Support => 15.0,
            Self::Meta => 15.0,
            Self::Age => 15.0,
            Self::Caption => 24.0,
            Self::Label => 24.0,
            Self::Source => 19.0,
        }
    }
}

/// 文字在设置页里属于哪一组：前缀（段名／分组标题／标签）或正文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InkKind {
    Prefix,
    Body,
}

/// 上游动态状态卡与上游警频卡共用的外观覆盖。全部字段按 1080p 设计像素
/// 表达；未设置时保持上游原始外观（字号 20/17/18/15、24/19，颜色与透明度
/// 也保持上游语义色）。设置页里的自定义颜色、不透明度、字号和字间距通过
/// 它在不改变上游排版逻辑的前提下生效。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UpstreamLook {
    pub headline: f32,
    pub heading: f32,
    pub body: f32,
    pub support: f32,
    pub meta: f32,
    pub age: f32,
    pub caption: f32,
    pub label: f32,
    pub source: f32,
    pub prefix_color: Option<[u8; 3]>,
    pub prefix_opacity: f32,
    pub body_color: Option<[u8; 3]>,
    pub body_opacity: f32,
}

impl Default for UpstreamLook {
    fn default() -> Self {
        Self {
            headline: Px::Headline.default_size(),
            heading: Px::Heading.default_size(),
            body: Px::Body.default_size(),
            support: Px::Support.default_size(),
            meta: Px::Meta.default_size(),
            age: Px::Age.default_size(),
            caption: Px::Caption.default_size(),
            label: Px::Label.default_size(),
            source: Px::Source.default_size(),
            prefix_color: None,
            prefix_opacity: 1.0,
            body_color: None,
            body_opacity: 1.0,
        }
    }
}

impl UpstreamLook {
    pub(crate) fn px(&self, kind: Px) -> f32 {
        match kind {
            Px::Headline => self.headline,
            Px::Heading => self.heading,
            Px::Body => self.body,
            Px::Support => self.support,
            Px::Meta => self.meta,
            Px::Age => self.age,
            Px::Caption => self.caption,
            Px::Label => self.label,
            Px::Source => self.source,
        }
    }

    pub(crate) fn opacity(&self, kind: InkKind) -> f32 {
        match kind {
            InkKind::Prefix => self.prefix_opacity,
            InkKind::Body => self.body_opacity,
        }
    }

    pub(crate) fn hidden(&self) -> bool {
        self.prefix_opacity <= 0.0 && self.body_opacity <= 0.0
    }

    /// 把设置页的覆盖应用到上游原本的语义色上：自定义颜色只替换 RGB，
    /// 不透明度按组相乘；没自定义颜色时保留上游语义色（角色色、威胁红等）。
    pub(crate) fn ink(&self, kind: InkKind, color: Color) -> Color {
        let (rgb, opacity) = match kind {
            InkKind::Prefix => (self.prefix_color, self.prefix_opacity),
            InkKind::Body => (self.body_color, self.body_opacity),
        };
        let mut out = color;
        if let Some([r, g, b]) = rgb {
            out.r = f32::from(r) / 255.0;
            out.g = f32::from(g) / 255.0;
            out.b = f32::from(b) / 255.0;
        }
        out.a = (out.a * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        out
    }
}

/// 文本测量接口。Windows 实现包一层 `Surface::measure`。
pub(crate) trait Metrics {
    fn advance(&self, text: &str, size: f32, weight: Weight) -> f32;
    fn line_height(&self, size: f32, weight: Weight) -> f32;

    /// 当前外观覆盖。测试与默认调用返回 `None`，保持上游原始字号与颜色。
    fn look(&self) -> Option<&UpstreamLook> {
        None
    }

    /// 某类文字在本次渲染里用的设计像素字号。
    fn px(&self, kind: Px) -> f32 {
        self.look()
            .map_or_else(|| kind.default_size(), |look| look.px(kind))
    }

    /// 某组文字当前的透明度系数（0–1）。
    fn ink_alpha(&self, kind: InkKind) -> f32 {
        self.look().map_or(1.0, |look| look.opacity(kind))
    }

    /// 应用设置页的颜色与不透明度覆盖。
    fn ink(&self, kind: InkKind, color: Color) -> Color {
        self.look().map_or(color, |look| look.ink(kind, color))
    }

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
