//! 立体声/多声道到单声道的下混。
//!
//! 识别器要的是一条单声道时间线。直接取 `(L+R)/2` 会把「只有一侧在响」的声音
//! 对折六个分贝，命中数直接往下掉。所以这里给出一个有符号的下混：一侧明显压过
//! 另一侧时整条取响的那一侧，两侧接近时取平均；多声道时用中置加权（见
//! `mix_channels`，与上游 `fingerprint.mono()` 一致）。
//!
//! ## 关键点：必须保留符号
//!
//! 「取响的那一侧」过去取的是幅值（`abs()` 之后的值），输出成了**全波整流**：
//! 波形被折到只剩正半轴，相位关系和频谱峰位都被破坏。参考指纹是用干净的
//! 有符号音频建出来的，整流过的波形和它对不上，命中数会直接掉到门槛以下
//! （`police_sequence` 要 6 个不同哈希，整流后常常凑不满）。
//!
//! 保留符号之后，这一路和左右单声道是同一套有符号信号，命中数不再塌。

/// 一侧压过另一侧的绝对幅度门限。
///
/// 低于这个幅度的差异没有意义（只是量化噪声），不值得为它单独走一条视图。
const DOMINANT_LEVEL: i32 = 1_000;

/// 一侧压过另一侧多少倍才算「压过」。
const DOMINANT_RATIO: i32 = 4;

/// 32 bit 浮点采样下的同一门限（-1.0..=1.0 归一化后）。
const DOMINANT_LEVEL_F32: f32 = DOMINANT_LEVEL as f32 / 32_768.0;

/// 浮点立体声下混（采集层已经拿到 float32 时用这一条，少一次量化）。
///
/// 判据和 [`mix_stereo`] 完全一致，只是输入是归一化浮点：一侧明显压过另一侧
/// 时整条取响的那一侧（保留符号），两侧接近时取平均。
pub fn mix_stereo_f32(left: f32, right: f32) -> f32 {
    let louder = left.abs().max(right.abs());
    let quieter = left.abs().min(right.abs());
    if louder > DOMINANT_LEVEL_F32 && louder > quieter * DOMINANT_RATIO as f32 {
        if left.abs() >= right.abs() {
            left
        } else {
            right
        }
    } else {
        (left + right) * 0.5
    }
}

/// 把一帧立体声样本下混成单声道。
///
/// `left` / `right` 是 16 bit 采样的**有符号**整数值，返回 -1.0..=1.0 的浮点。
///
/// 有符号是硬要求：整流过的波形和参考指纹对不上。抗相位的场景不在这里处理——
/// 左右反相时 `(L+R)/2` 正好抵消成 0，识别层会用三视图（混音/左/右）绕开
/// 这一路（见 `radio::silence_and_view`）。
pub fn mix_stereo(left: i32, right: i32) -> f32 {
    let louder = left.abs().max(right.abs());
    let quieter = left.abs().min(right.abs());
    if louder > DOMINANT_LEVEL && louder > quieter.saturating_mul(DOMINANT_RATIO) {
        // 取响的那一侧的**有符号**原值，不是它的幅值。
        if left.abs() >= right.abs() {
            left as f32 / 32_768.0
        } else {
            right as f32 / 32_768.0
        }
    } else {
        (left + right) as f32 / 65_536.0
    }
}

/// 多声道（WAVEFORMATEXTENSIBLE）到单声道的中置加权下混，沿用上游
/// `fingerprint.mono()` 的权重：中置 0.625，左右 0.1875（有中置时）/0.5（无中置时），
/// 其余环绕/低音权重 0——和上游参考指纹用同一套变换，命中才对得上。
///
/// `mask` 是 `dwChannelMask`；`frame` 按掩码的扬声器位升序排列。掩码缺失或与声道数
/// 不一致时退化成所有声道的算术平均（等价旧的两声道 `(L+R)/2`）。
pub fn mix_channels(frame: &[f32], mask: u32) -> f32 {
    let channels = frame.len();
    if channels == 0 {
        return 0.0;
    }
    if channels == 1 {
        return frame[0];
    }
    const FL: u32 = 0x1;
    const FR: u32 = 0x2;
    const FC: u32 = 0x4;
    let speakers = mask.count_ones() as usize;
    if mask == 0 || speakers != channels {
        // 没有可信的声道掩码：平均，和两声道时的旧行为一致。
        return frame.iter().copied().sum::<f32>() / channels as f32;
    }
    let has_center = mask & FC != 0;
    let mut sum = 0.0f32;
    for (index, &sample) in frame.iter().enumerate() {
        let bit = 1u32 << index;
        let weight = if bit & FC != 0 {
            0.625
        } else if bit & FL != 0 || bit & FR != 0 {
            if has_center {
                0.1875
            } else {
                0.5
            }
        } else {
            0.0
        };
        sum += weight * sample;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_equal_sides_are_averaged() {
        assert!((mix_stereo(8_000, 8_000) - 8_000 as f32 / 32_768.0).abs() < 1e-6);
        assert!((mix_stereo(-8_000, -8_000) + 8_000 as f32 / 32_768.0).abs() < 1e-6);
        assert!((mix_stereo(8_000, -8_000)).abs() < 1e-6);
    }

    #[test]
    fn a_dominant_side_keeps_its_own_level_and_its_sign() {
        // 右侧压过左侧：整条取右侧，幅度不打折。
        let mixed = mix_stereo(100, 20_000);
        assert!((mixed - 20_000 as f32 / 32_768.0).abs() < 1e-6);
        // 同一个响度但相位相反：符号必须跟着过去。
        let negative = mix_stereo(100, -20_000);
        assert!(negative < 0.0, "整流会把负半轴折掉：{negative}");
        assert!((negative + 20_000 as f32 / 32_768.0).abs() < 1e-6);
        // 左侧压过右侧时同理。
        let left = mix_stereo(-20_000, 100);
        assert!(left < 0.0, "整流会把负半轴折掉：{left}");
        assert!((left + 20_000 as f32 / 32_768.0).abs() < 1e-6);
    }

    #[test]
    fn similar_sides_stay_averaged_even_when_one_is_louder() {
        // 两倍以内不算「压过」，取平均。
        let mixed = mix_stereo(10_000, 4_000);
        assert!((mixed - 7_000 as f32 / 32_768.0).abs() < 1e-6);
    }

    #[test]
    fn quiet_differences_are_not_treated_as_dominant() {
        // 幅度门限以下不拆侧，免得把量化噪声放大。
        let mixed = mix_stereo(100, 900);
        assert!((mixed - 500 as f32 / 32_768.0).abs() < 1e-6);
    }

    #[test]
    fn float_mix_matches_the_integer_dominant_rule() {
        // 一侧压过 4 倍：取响侧原值（含符号）。
        assert!((mix_stereo_f32(0.003, 0.6) - 0.6).abs() < 1e-6);
        assert!(mix_stereo_f32(0.003, -0.6) < 0.0);
        // 两侧接近：取平均。
        assert!((mix_stereo_f32(0.5, 0.2) - 0.35).abs() < 1e-6);
        // 门限以下不拆侧，避免放大噪声。
        assert!((mix_stereo_f32(0.001, 0.02) - 0.0105).abs() < 1e-6);
    }

    #[test]
    fn a_center_channel_dominates_the_downmix_like_upstream() {
        // 5.1：FL FR FC LFE BL BR，掩码 0x3F。中置 0.625、左右各 0.1875。
        let frame = [0.1, 0.1, 0.8, 0.9, 0.2, 0.2];
        let mixed = mix_channels(&frame, 0x3F);
        let expect = 0.625 * 0.8 + 0.1875 * 0.1 + 0.1875 * 0.1;
        assert!((mixed - expect).abs() < 1e-6);
    }

    #[test]
    fn a_mask_that_does_not_match_the_channel_count_falls_back_to_the_average() {
        // 6 个采样但掩码只声明 FL|FR（2 位）：不能信这个掩码，退回算术平均。
        let frame = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6];
        let masked_wrong = mix_channels(&frame, 0x1 | 0x2);
        let average = frame.iter().sum::<f32>() / frame.len() as f32;
        assert!((masked_wrong - average).abs() < 1e-9);
    }

    #[test]
    fn a_missing_mask_falls_back_to_a_plain_average() {
        assert!((mix_channels(&[0.2, 0.4], 0) - 0.3).abs() < 1e-6);
        // 只有一个声道时原样返回。
        assert!((mix_channels(&[0.7], 0) - 0.7).abs() < 1e-6);
    }
}
