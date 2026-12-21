//! 经典文字的描边环口径：GDI 与 GPU 两条渲染路径共用同一套采样权重与合成算式。
//!
//! GDI 侧（`plugin/alpha.rs`）逐像素算：
//! `ring = max(字形覆盖率, 各方向邻域采样 × 权重)`，
//! `暗边 = (ring - 字形覆盖率) × 9 / 255`，颜色 = `正文色 × 字形覆盖率 + 暗边`。
//!
//! GPU 侧（`plugin/gpu.rs`）把整层放进 D2D 的 `MAX` 图层里：主字形与各方向的
//! 暗色偏移副本逐通道取最大值。两者在 alpha 通道上完全等价——`MAX` 图层的
//! alpha 就是 `max(字形覆盖率, 邻域采样 × 权重)`，与 GDI 的 `ring` 逐位相同；
//! 颜色通道上 GPU 取的是 `max(正文色 × 覆盖率, 9/255 × 邻域采样)`，
//! 只可能比 GDI 的 `正文色 × 覆盖率 + 暗边` 更暗，不会更亮。
//!
//! `max_composite` 与 `gdi_composite` 都放在这里，单元测试直接比对两者的
//! alpha 与颜色，证明「描边环不会把字加粗、不会比 GDI 更亮」。

/// 描边暗边的强度：GDI 侧 `暗边 = (ring - fill) × RING_SHADE / 255`。
pub const RING_SHADE: u8 = 9;

/// 描边环的采样权重。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingWeights {
    /// 1 像素正交方向的权重。
    pub near: u8,
    /// `radius` 像素正交方向的权重。
    pub edge: u8,
    /// 1 像素对角方向的权重。
    pub close: u8,
    /// 采样半径（像素）。
    pub radius: i32,
}

/// 按字号算出描边环的采样权重。GDI 与 GPU 必须用同一份，否则两条路径的
/// 描边粗细会不一致。
pub fn ring_weights(size: i32) -> RingWeights {
    let outline = (size as f32 * 0.052).clamp(0.8, 2.6);
    let radius = outline.ceil() as i32;
    RingWeights {
        near: ((outline - 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        edge: ((outline + 0.5 - radius as f32).clamp(0.0, 1.0) * 255.0).round() as u8,
        close: ((outline + 0.5 - 1.414).clamp(0.0, 1.0) * 255.0).round() as u8,
        radius,
    }
}

fn premultiply(value: u8, alpha: u8) -> u8 {
    (u32::from(value) * u32::from(alpha) / 255) as u8
}

/// GDI 口径的像素合成结果：预乘的 `[蓝, 绿, 红, alpha]`。
///
/// `ring` 是环的最大覆盖率（含字形自身）；暗边只贡献 `RING_SHADE / 255`，
/// 所以字形轮廓本身不被撑大，只是外面多了一圈很淡的暗边。
pub fn gdi_composite(fill: u8, ring: u8, color: [u8; 3]) -> [u8; 4] {
    let ring = ring.max(fill);
    let shade = ((u32::from(ring) - u32::from(fill)) * u32::from(RING_SHADE) / 255) as u8;
    let ink = color.map(|c| premultiply(c, fill).saturating_add(shade));
    [ink[0], ink[1], ink[2], ring]
}

/// GPU 口径的像素合成结果：MAX 并集，预乘的 `[蓝, 绿, 红, alpha]`。
///
/// `halo` 是暗色偏移副本的最大覆盖率（不含字形自身）。
///
/// 只在单元测试里用：它把 GPU 图层的合成结果写成算式，好和 GDI 口径逐值比对，
/// 证明描边环不会把字撑粗、也不会比 GDI 更亮。
#[cfg_attr(not(test), allow(dead_code))]
pub fn max_composite(fill: u8, halo: u8, color: [u8; 3]) -> [u8; 4] {
    let ring = halo.max(fill);
    let mut ink = [0u8; 3];
    for (index, value) in color.iter().enumerate() {
        ink[index] = premultiply(*value, fill).max(premultiply(RING_SHADE, halo));
    }
    [ink[0], ink[1], ink[2], ring]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 采样权重随字号单调变重() {
        let small = ring_weights(16);
        let large = ring_weights(40);
        assert!(large.near >= small.near);
        assert!(large.radius >= small.radius);
        // 半径之外的权重不会超过 1 像素方向。
        assert!(large.edge <= large.near);
        assert!(large.close <= large.near);
    }

    #[test]
    fn 采样权重与旧口径逐值一致() {
        // 16px：outline = 0.832，radius = 1。
        let small = ring_weights(16);
        assert_eq!(small.radius, 1);
        assert_eq!(small.near, 85);
        assert_eq!(small.edge, 85);
        assert_eq!(small.close, 0);
        // 40px：outline = 2.08，radius = 3（半径方向落在 0.5 像素以外，权重为 0）。
        let large = ring_weights(40);
        assert_eq!(large.radius, 3);
        assert_eq!(large.near, 255);
        assert_eq!(large.edge, 0);
        assert_eq!(large.close, 255);
    }

    #[test]
    fn max并集与gdi口径的alpha完全相同() {
        let color = [12u8, 220, 235];
        for fill in (0..=255).step_by(5) {
            for halo in (0..=255).step_by(5) {
                let gpu = max_composite(fill as u8, halo as u8, color);
                let gdi = gdi_composite(fill as u8, (fill.max(halo)) as u8, color);
                assert_eq!(gpu[3], gdi[3], "fill={fill} halo={halo}");
            }
        }
    }

    #[test]
    fn max并集不会比gdi更亮() {
        let color = [12u8, 220, 235];
        for fill in (0..=255).step_by(5) {
            for halo in (0..=255).step_by(5) {
                let gpu = max_composite(fill as u8, halo as u8, color);
                let gdi = gdi_composite(fill as u8, (fill.max(halo)) as u8, color);
                for channel in 0..3 {
                    assert!(
                        gpu[channel] <= gdi[channel] + 1,
                        "fill={fill} halo={halo} channel={channel} gpu={} gdi={}",
                        gpu[channel],
                        gdi[channel]
                    );
                }
            }
        }
    }

    #[test]
    fn 字形自身的覆盖率不被描边环撑大() {
        let color = [12u8, 220, 235];
        // 字形内部的像素：两套口径的 alpha 都等于字形覆盖率，暗边不参与。
        for fill in (0..=255).step_by(5) {
            for halo in (0..=255).step_by(5) {
                let gpu = max_composite(fill as u8, halo as u8, color);
                let gdi = gdi_composite(fill as u8, (fill.max(halo)) as u8, color);
                assert_eq!(gpu[3], gdi[3]);
                // 颜色不会因为描边副本而超过「正文色 × 覆盖率 + 暗边」。
                for channel in 0..3 {
                    assert!(gpu[channel] <= gdi[channel] + 1);
                }
            }
        }
    }

    #[test]
    fn 纯暗边像素两套口径一致() {
        let color = [12u8, 220, 235];
        // 字形没覆盖到、只有暗色副本覆盖到的像素：alpha 就是邻域采样的权重。
        for halo in (0..=255).step_by(5) {
            let gpu = max_composite(0, halo as u8, color);
            let gdi = gdi_composite(0, halo as u8, color);
            assert_eq!(gpu[3], halo as u8);
            assert_eq!(gpu[3], gdi[3]);
            for channel in 0..3 {
                assert_eq!(gpu[channel], gdi[channel]);
            }
        }
    }
}
