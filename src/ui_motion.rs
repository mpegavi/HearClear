//! 共享的缓动曲线：所有界面动画都从这里取时间曲线，保证起停柔和、节奏一致。
//!
//! 输入输出都是 0..=1 的进度（端点精确为 0 和 1，越界会夹紧）。
//! 窗口动画在 Windows 渲染端使用，设置界面的进度条也复用这里的往返曲线。

/// 把进度夹紧到 0..=1。
fn unit(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

/// 三次平滑（smoothstep）：两端速度为零，中段最顺，适合滚动与位移。
pub fn smoothstep(t: f32) -> f32 {
    let t = unit(t);
    t * t * (3.0 - 2.0 * t)
}

/// 先快后慢（ease-out cubic）：适合淡入、进入、高亮回落到静止。
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = unit(t);
    1.0 - (1.0 - t).powi(3)
}

/// 更柔和的先快后慢（ease-out quint）：用于短距离滑入，落点更稳。
pub fn ease_out_quint(t: f32) -> f32 {
    let t = unit(t);
    1.0 - (1.0 - t).powi(5)
}

/// 两头慢、中段快（ease-in-out cubic）：适合尺寸变化与收起。
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = unit(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// 淡入曲线：起步立即有反馈，末尾轻轻停住。
pub fn fade_in(t: f32) -> f32 {
    ease_out_cubic(t)
}

/// 淡出曲线：先稳住再加速离开，最后轻轻收尾（返回剩余可见度 1→0）。
pub fn fade_out(t: f32) -> f32 {
    1.0 - ease_in_out_cubic(t)
}

/// 线性插值，`t` 会夹紧到 0..=1。
pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * unit(t)
}

/// 进度转 0..=255 透明度。
pub fn alpha(level: f32) -> u8 {
    (unit(level) * 255.0).round() as u8
}

/// 循环往返（0→1→0）：两端速度为零，适合不确定进度的滑块。
/// `t` 是 0..=1 的循环相位。
pub fn ping_pong(t: f32) -> f32 {
    let phase = t - t.floor();
    let triangle = 1.0 - (2.0 * phase - 1.0).abs();
    smoothstep(triangle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn curves_hit_exact_endpoints() {
        for curve in [
            smoothstep,
            ease_out_cubic,
            ease_out_quint,
            ease_in_out_cubic,
            fade_in,
        ] {
            assert!(approx(curve(0.0), 0.0));
            assert!(approx(curve(1.0), 1.0));
            assert!(approx(curve(-1.0), 0.0));
            assert!(approx(curve(2.0), 1.0));
        }
        assert!(approx(fade_out(0.0), 1.0));
        assert!(approx(fade_out(1.0), 0.0));
    }

    #[test]
    fn curves_advance_monotonically() {
        let curves: [fn(f32) -> f32; 5] = [
            smoothstep,
            ease_out_cubic,
            ease_out_quint,
            ease_in_out_cubic,
            fade_in,
        ];
        for curve in curves {
            let mut last = 0.0;
            for step in 0..=100 {
                let value = curve(step as f32 / 100.0);
                assert!(value >= last - f32::EPSILON, "step {step}");
                assert!((0.0..=1.0).contains(&value));
                last = value;
            }
        }
        let mut last = 1.0;
        for step in 0..=100 {
            let value = fade_out(step as f32 / 100.0);
            assert!(value <= last + f32::EPSILON, "step {step}");
            last = value;
        }
    }

    #[test]
    fn ease_out_curves_lead_linear_midway() {
        assert!(approx(smoothstep(0.5), 0.5));
        assert!(smoothstep(0.25) < 0.25);
        assert!(ease_out_cubic(0.5) > 0.5 + 0.1);
        assert!(ease_out_quint(0.5) > ease_out_cubic(0.5));
        assert!(approx(ease_in_out_cubic(0.5), 0.5));
        assert!(approx(fade_out(0.5), 0.5));
        // 淡出中点之后加速离开。
        assert!(fade_out(0.8) < 0.25);
    }

    #[test]
    fn alpha_clamps_and_rounds() {
        assert_eq!(alpha(0.0), 0);
        assert_eq!(alpha(0.5), 128);
        assert_eq!(alpha(1.0), 255);
        assert_eq!(alpha(-0.2), 0);
        assert_eq!(alpha(1.5), 255);
    }

    #[test]
    fn ping_pong_turns_softly_at_both_ends() {
        assert!(approx(ping_pong(0.0), 0.0));
        assert!(approx(ping_pong(0.25), 0.5));
        assert!(approx(ping_pong(0.5), 1.0));
        assert!(approx(ping_pong(0.75), 0.5));
        assert!(approx(ping_pong(1.0), 0.0));
        // 越靠近折返点，变化越慢（不是折线）。
        let near = ping_pong(0.05) - ping_pong(0.0);
        let mid = ping_pong(0.3) - ping_pong(0.25);
        assert!(near < mid * 0.5, "near {near} mid {mid}");
        assert!(ping_pong(-0.25) < 1.0 && ping_pong(2.5) == 1.0);
    }
}
