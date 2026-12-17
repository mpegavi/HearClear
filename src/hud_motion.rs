//! 警频面板展开/收起的阶段几何（纯计算，Windows 渲染端调用）。
//!
//! 展开 360 ms：点（50 ms）→ 竖线（80 ms）→ 横向面板（230 ms）；
//! 收起 300 ms 反向：横向收拢（230 ms）→ 竖线收回（50 ms）→ 点（20 ms）。
//! 这里只算「此刻该露出面板的多大比例、贴在屏幕哪一侧」，把比例落到像素
//! 裁切由 `plugin/alpha.rs::Surface::clip_to` 与 `plugin/overlay.rs` 的状态机完成。

use std::time::Duration;

/// 点阶段时长（毫秒）。
pub(crate) const DOT_MS: f32 = 50.0;
/// 竖线阶段时长（毫秒）。
pub(crate) const LINE_MS: f32 = 80.0;
/// 横向展开阶段时长（毫秒）。
pub(crate) const OPEN_MS: f32 = 230.0;
/// 展开总时长（360 ms）。
pub(crate) const EXPAND_MS: f32 = DOT_MS + LINE_MS + OPEN_MS;
/// 收起总时长（300 ms）。
pub(crate) const COLLAPSE_MS: f32 = 300.0;
/// 收起时横向收拢的时长（毫秒）。
pub(crate) const COLLAPSE_OPEN_MS: f32 = 230.0;
/// 收起时竖线收回的时长（毫秒），之后只剩一个点。
pub(crate) const COLLAPSE_LINE_MS: f32 = 50.0;
/// 点/线的最小粗细（像素）。
pub(crate) const EDGE_PX: i32 = 4;

/// 面板可见区域占完整面板的比例（0..=1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reveal {
    pub width: f32,
    pub height: f32,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn millis(elapsed: Duration) -> f32 {
    elapsed.as_secs_f32() * 1000.0
}

/// 展开到某一时刻的可见比例；`None` 表示展开完成（显示完整面板，不再裁切）。
pub(crate) fn expand_reveal(elapsed: Duration) -> Option<Reveal> {
    let elapsed = millis(elapsed);
    if elapsed >= EXPAND_MS {
        return None;
    }
    if elapsed < DOT_MS {
        return Some(Reveal {
            width: 0.0,
            height: 0.0,
        });
    }
    if elapsed < DOT_MS + LINE_MS {
        let t = smooth((elapsed - DOT_MS) / LINE_MS);
        return Some(Reveal {
            width: 0.0,
            height: t,
        });
    }
    let t = smooth((elapsed - DOT_MS - LINE_MS) / OPEN_MS);
    Some(Reveal {
        width: t,
        height: 1.0,
    })
}

/// 收起到某一时刻的可见比例；`None` 表示收起完成（可以隐藏窗口）。
pub(crate) fn collapse_reveal(elapsed: Duration) -> Option<Reveal> {
    let elapsed = millis(elapsed);
    if elapsed >= COLLAPSE_MS {
        return None;
    }
    if elapsed < COLLAPSE_OPEN_MS {
        let t = smooth(elapsed / COLLAPSE_OPEN_MS);
        return Some(Reveal {
            width: 1.0 - t,
            height: 1.0,
        });
    }
    if elapsed < COLLAPSE_OPEN_MS + COLLAPSE_LINE_MS {
        let t = smooth((elapsed - COLLAPSE_OPEN_MS) / COLLAPSE_LINE_MS);
        return Some(Reveal {
            width: 0.0,
            height: 1.0 - t,
        });
    }
    Some(Reveal {
        width: 0.0,
        height: 0.0,
    })
}

/// 把比例换成 Surface 坐标下的裁切矩形：水平贴 `anchor_right` 一侧（否则贴左），
/// 垂直居中。比例 0 时仍保留一个 `EDGE_PX × EDGE_PX` 的点，不会裁成空矩形。
pub(crate) fn reveal_rect(size: [i32; 2], reveal: Reveal, anchor_right: bool) -> [i32; 4] {
    let width = size[0].max(1);
    let height = size[1].max(1);
    let min_width = EDGE_PX.min(width);
    let min_height = EDGE_PX.min(height);
    let shown_width = ((width as f32) * reveal.width.clamp(0.0, 1.0)).round() as i32;
    let shown_height = ((height as f32) * reveal.height.clamp(0.0, 1.0)).round() as i32;
    let shown_width = shown_width.clamp(min_width, width);
    let shown_height = shown_height.clamp(min_height, height);
    let top = (height - shown_height) / 2;
    if anchor_right {
        [width - shown_width, top, width, top + shown_height]
    } else {
        [0, top, shown_width, top + shown_height]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.0)
    }

    #[test]
    fn the_panel_opens_as_a_dot_then_a_line_then_sideways() {
        // 360 ms 总时长：点 50 + 竖线 80 + 横向 230。
        assert_eq!(EXPAND_MS, 360.0);
        let dot = expand_reveal(at(10.0)).expect("dot phase");
        assert_eq!(
            dot,
            Reveal {
                width: 0.0,
                height: 0.0
            }
        );
        let line = expand_reveal(at(90.0)).expect("line phase");
        assert_eq!(line.width, 0.0);
        assert!(line.height > 0.0 && line.height < 1.0, "{line:?}");
        let open = expand_reveal(at(250.0)).expect("open phase");
        assert_eq!(open.height, 1.0);
        assert!(open.width > 0.0 && open.width < 1.0, "{open:?}");
        assert!(expand_reveal(at(360.0)).is_none());
    }

    #[test]
    fn the_collapse_is_the_reverse_in_300_ms() {
        assert_eq!(COLLAPSE_MS, 300.0);
        let closing = collapse_reveal(at(100.0)).expect("closing");
        assert_eq!(closing.height, 1.0);
        assert!(closing.width > 0.0 && closing.width < 1.0, "{closing:?}");
        let line = collapse_reveal(at(255.0)).expect("line");
        assert_eq!(line.width, 0.0);
        assert!(line.height > 0.0 && line.height < 1.0, "{line:?}");
        let dot = collapse_reveal(at(290.0)).expect("dot");
        assert_eq!(
            dot,
            Reveal {
                width: 0.0,
                height: 0.0
            }
        );
        assert!(collapse_reveal(at(300.0)).is_none());
    }

    #[test]
    fn the_reveal_is_monotonic_in_both_directions() {
        let (mut width, mut height) = (0.0_f32, 0.0_f32);
        for step in 0..36 {
            let reveal = expand_reveal(at(f64::from(step) * 10.0)).unwrap_or(Reveal {
                width: 1.0,
                height: 1.0,
            });
            assert!(reveal.width >= width - f32::EPSILON, "step {step}");
            assert!(reveal.height >= height - f32::EPSILON, "step {step}");
            width = reveal.width;
            height = reveal.height;
        }
        let (mut width, mut height) = (1.0_f32, 1.0_f32);
        for step in 0..30 {
            let reveal = collapse_reveal(at(f64::from(step) * 10.0)).unwrap_or(Reveal {
                width: 0.0,
                height: 0.0,
            });
            assert!(reveal.width <= width + f32::EPSILON, "step {step}");
            assert!(reveal.height <= height + f32::EPSILON, "step {step}");
            width = reveal.width;
            height = reveal.height;
        }
    }

    #[test]
    fn the_clip_hugs_the_screen_edge_and_centers_vertically() {
        let size = [200, 100];
        let dot = Reveal {
            width: 0.0,
            height: 0.0,
        };
        assert_eq!(reveal_rect(size, dot, true), [196, 48, 200, 52]);
        assert_eq!(reveal_rect(size, dot, false), [0, 48, 4, 52]);
        let half = Reveal {
            width: 0.5,
            height: 1.0,
        };
        assert_eq!(reveal_rect(size, half, true), [100, 0, 200, 100]);
        assert_eq!(reveal_rect(size, half, false), [0, 0, 100, 100]);
        let full = Reveal {
            width: 1.0,
            height: 1.0,
        };
        assert_eq!(reveal_rect(size, full, true), [0, 0, 200, 100]);
    }
}
