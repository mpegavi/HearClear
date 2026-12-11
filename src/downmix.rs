//! 立体声/多声道到单声道的下混。
//!
//! 识别器要的是一条单声道时间线，而采集层交上来的是端点原生声道数的
//! `float32` 帧。这里只做一件事：按 `dwChannelMask` 做中置加权下混
//! （见 [`mix_channels`]，与上游 `fingerprint.mono()` 同一套权重）。
//!
//! ## 有符号是硬要求
//!
//! 早年这一路有一支「一侧明显更响就整条取响的那一侧」的整型分支，取的是
//! `abs()` 之后的幅值，输出成了**全波整流**：波形被折到只剩正半轴，相位关系
//! 和频谱峰位都被破坏。参考指纹是用干净的有符号音频建的，整流过的波形和它
//! 对不上，命中数会直接掉到门槛以下（`police_sequence` 要 6 个不同哈希，
//! 整流后常常凑不满）。现在输入统一是有符号 `float32`，那支分支已经删掉；
//! 抗相位（左右反相抵成 0）交给识别层的三视图（混音/左/右）绕开，见
//! `radio::silence_and_view`。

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

    #[test]
    fn a_sign_is_kept_so_the_wave_stays_a_wave() {
        // 有符号是硬要求：整流过的波形和参考指纹对不上（见模块文档）。
        assert!((mix_channels(&[-0.6, -0.2], 0) + 0.4).abs() < 1e-6);
        let frame = [-0.1, 0.1, -0.8, 0.9, -0.2, 0.2];
        assert!(mix_channels(&frame, 0x3F) < 0.0);
    }
}
