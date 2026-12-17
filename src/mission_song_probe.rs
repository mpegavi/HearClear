//! Upstream `mission_song_probe.py`：被对白/玩法盖住的故事歌曲用的窄范围签名。
//!
//! 先把 PCM 重采样到 5 kHz，再过零相位 3 阶 Butterworth 带通
//! （145–2050 Hz），只保留每个样本的符号。匹配是对参考符号和查询波形做
//! 归一化互相关（FFT），因此只剩极性也还能对齐，同时幅度和语音混入都不会
//! 改变参考。

use crate::Result;
use serde::Deserialize;
use std::f64::consts::PI;

pub const RATE: usize = 5000;

/// `scipy.signal.butter(3, (145, 2050), btype="bandpass", fs=5000, output="sos")`。
const SOS: [[f64; 6]; 3] = [
    [
        4.64518453073020920e-01,
        9.29036906146041841e-01,
        4.64518453073020920e-01,
        1.0,
        1.33476571748857431e+00,
        5.87614467799818407e-01,
    ],
    [
        1.0,
        0.0,
        -1.0,
        1.0,
        -2.93900007642268646e-01,
        -4.36473628083768606e-01,
    ],
    [
        1.0,
        -2.0,
        1.0,
        1.0,
        -1.80705422471639965e+00,
        8.38242257558018733e-01,
    ],
];

/// `scipy.signal.sosfilt_zi(SOS)`，与上游 `sosfiltfilt` 的初始条件一致。
const ZI: [[f64; 2]; 3] = [
    [1.71289927248556267e-01, 9.09082500476927763e-02],
    [-6.35808380321577160e-01, -6.35808380321577160e-01],
    [0.0, 0.0],
];

/// `padlen` for this three-section SOS (scipy `sosfiltfilt` default).
const PAD: usize = 21;

#[derive(Clone, Debug, Deserialize)]
pub struct ProbeDocument {
    pub samples: usize,
    pub signs: String,
}

/// 零相位 Butterworth 带通，逐段直接 II 型转置滤波，带稳态初值；
/// 对应上游 `signal.sosfiltfilt(FILTER, x).astype(np.float32)`。
fn sosfilt_initial(input: &[f64], zi: [[f64; 2]; 3]) -> Vec<f64> {
    let mut values = input.to_vec();
    for (index, row) in SOS.iter().enumerate() {
        let (b0, b1, b2, a1, a2) = (row[0], row[1], row[2], row[4], row[5]);
        let (mut z1, mut z2) = (zi[index][0], zi[index][1]);
        for value in values.iter_mut() {
            let x = *value;
            let y = b0 * x + z1;
            z1 = b1 * x - a1 * y + z2;
            z2 = b2 * x - a2 * y;
            *value = y;
        }
    }
    values
}

fn sosfiltfilt(input: &[f64]) -> Vec<f64> {
    let length = input.len();
    if length == 0 {
        return Vec::new();
    }
    // scipy `odd_ext`: reflect around the endpoints with a sign flip.
    let pad = PAD.min(length.saturating_sub(1));
    let mut extended = Vec::with_capacity(length + 2 * pad);
    for index in (1..=pad).rev() {
        extended.push(2.0 * input[0] - input[index]);
    }
    extended.extend_from_slice(input);
    for index in 1..=pad {
        extended.push(2.0 * input[length - 1] - input[length - 1 - index]);
    }
    // Forward pass starts at the steady state for the first sample.
    let mut start = [[0.0; 2]; 3];
    for (slot, z) in start.iter_mut().zip(ZI) {
        *slot = [z[0] * extended[0], z[1] * extended[0]];
    }
    let mut forward = sosfilt_initial(&extended, start);
    let last = *forward.last().unwrap_or(&0.0);
    let mut reverse: Vec<f64> = forward.drain(..).rev().collect();
    let mut back = [[0.0; 2]; 3];
    for (slot, z) in back.iter_mut().zip(ZI) {
        *slot = [z[0] * last, z[1] * last];
    }
    reverse = sosfilt_initial(&reverse, back);
    reverse.reverse();
    reverse.truncate(length + pad);
    reverse.drain(..pad);
    reverse
}

/// 5000 Hz 重采样 + 上述零相位带通；返回 f32，与上游逐样本对齐。
pub fn bandlimited(pcm: &[f32], rate: u32) -> Vec<f32> {
    let resampled = crate::fingerprint::resample(pcm, rate, RATE as u32);
    let input: Vec<f64> = resampled.iter().map(|&value| f64::from(value)).collect();
    sosfiltfilt(&input)
        .into_iter()
        .map(|value| value as f32)
        .collect()
}

fn base64_decode(text: &str) -> Result<Vec<u8>> {
    let table = |byte: u8| -> Option<u8> {
        Some(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    };
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err("invalid mission song signature".into());
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let mut values = [0u8; 4];
        for (slot, &byte) in values.iter_mut().zip(chunk) {
            if byte == b'=' {
                *slot = 0;
            } else {
                *slot = table(byte).ok_or("invalid mission song signature")?;
            }
        }
        let padding = chunk.iter().filter(|&&byte| byte == b'=').count();
        if padding > 2 || (!last && padding > 0) {
            return Err("invalid mission song signature".into());
        }
        if (padding >= 1 && chunk[3] != b'=')
            || (padding == 2 && chunk[2] != b'=')
            || (padding > 0 && chunk[..4 - padding].contains(&b'='))
        {
            return Err("invalid mission song signature".into());
        }
        let bits = (u32::from(values[0]) << 18)
            | (u32::from(values[1]) << 12)
            | (u32::from(values[2]) << 6)
            | u32::from(values[3]);
        output.push((bits >> 16) as u8);
        if padding < 2 {
            output.push((bits >> 8) as u8);
        }
        if padding < 1 {
            output.push(bits as u8);
        }
    }
    Ok(output)
}

#[cfg(test)]
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let mut block = [0u8; 3];
        block[..chunk.len()].copy_from_slice(chunk);
        let bits = (u32::from(block[0]) << 16) | (u32::from(block[1]) << 8) | u32::from(block[2]);
        output.push(ALPHABET[(bits >> 18) as usize & 63] as char);
        output.push(ALPHABET[(bits >> 12) as usize & 63] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[(bits >> 6) as usize & 63] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[bits as usize & 63] as char
        } else {
            '='
        });
    }
    output
}

/// 上游 `encode`：给测试或构建工具生成签名文档。
#[cfg(test)]
pub fn encode(pcm: &[f32], rate: u32) -> ProbeDocument {
    let filtered = bandlimited(pcm, rate);
    let mut packed = vec![0u8; (filtered.len() + 7) / 8];
    for (index, sample) in filtered.iter().enumerate() {
        if *sample >= 0.0 {
            packed[index / 8] |= 1 << (7 - index % 8);
        }
    }
    ProbeDocument {
        samples: filtered.len(),
        signs: base64_encode(&packed),
    }
}

#[derive(Clone, Copy, Debug)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    const ZERO: Self = Self { re: 0.0, im: 0.0 };
    fn add(self, other: Self) -> Self {
        Self {
            re: self.re + other.re,
            im: self.im + other.im,
        }
    }
    fn sub(self, other: Self) -> Self {
        Self {
            re: self.re - other.re,
            im: self.im - other.im,
        }
    }
    fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
}

fn fft(values: &mut [Complex], inverse: bool) {
    let length = values.len();
    let mut j = 0usize;
    for i in 1..length {
        let mut bit = length >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            values.swap(i, j);
        }
    }
    let mut size = 2usize;
    while size <= length {
        let angle = (if inverse { 2.0 } else { -2.0 }) * PI / size as f64;
        let (sin, cos) = angle.sin_cos();
        let step = Complex { re: cos, im: sin };
        let mut first = 0usize;
        while first < length {
            let mut weight = Complex { re: 1.0, im: 0.0 };
            for offset in 0..size / 2 {
                let a = values[first + offset];
                let b = values[first + offset + size / 2].mul(weight);
                values[first + offset] = a.add(b);
                values[first + offset + size / 2] = a.sub(b);
                weight = weight.mul(step);
            }
            first += size;
        }
        size <<= 1;
    }
    if inverse {
        let scale = 1.0 / length as f64;
        for value in values.iter_mut() {
            value.re *= scale;
            value.im *= scale;
        }
    }
}

/// `np.abs(np.correlate(reference, sample, "valid", "fft"))`。
///
/// `reference` 长 `M`，`sample` 长 `N`；输出第 `k` 项为
/// `|sum_j reference[k + j] * sample[j]|`，共 `M - N + 1` 项。
fn correlate_valid(reference: &[f32], sample: &[f32]) -> Vec<f64> {
    if sample.is_empty() || reference.len() < sample.len() {
        return Vec::new();
    }
    let needed = reference.len() + sample.len() - 1;
    let size = needed.next_power_of_two();
    let mut a = vec![Complex::ZERO; size];
    let mut b = vec![Complex::ZERO; size];
    for (slot, value) in a.iter_mut().zip(reference) {
        slot.re = f64::from(*value);
    }
    for (slot, value) in b.iter_mut().zip(sample) {
        slot.re = f64::from(*value);
    }
    fft(&mut a, false);
    fft(&mut b, false);
    for (left, right) in a.iter_mut().zip(&b) {
        // A * conj(B) gives cross-correlation at the valid lags directly.
        *left = left.mul(Complex {
            re: right.re,
            im: -right.im,
        });
    }
    fft(&mut a, true);
    a[..reference.len() - sample.len() + 1]
        .iter()
        .map(|value| (value.re * value.re + value.im * value.im).sqrt())
        .collect()
}

fn norm(sample: &[f32]) -> f64 {
    let sum: f64 = sample.iter().map(|&value| f64::from(value).powi(2)).sum();
    sum.sqrt() * (sample.len() as f64).sqrt()
}

#[derive(Clone, Debug)]
pub struct SongProbe {
    reference: Vec<f32>,
    #[cfg(test)]
    accept_all: bool,
}

impl SongProbe {
    pub fn decode(document: &ProbeDocument) -> Result<Self> {
        let count = document.samples;
        let packed = base64_decode(&document.signs)?;
        if !(3 * RATE..=720 * RATE).contains(&count) || packed.len() != (count + 7) / 8 {
            return Err("invalid mission song signature".into());
        }
        let mut reference = Vec::with_capacity(count);
        for index in 0..count {
            let bit = (packed[index / 8] >> (7 - index % 8)) & 1;
            reference.push(if bit == 1 { 1.0 } else { -1.0 });
        }
        Ok(Self {
            reference,
            #[cfg(test)]
            accept_all: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn test_accepting() -> Self {
        Self {
            reference: Vec::new(),
            accept_all: true,
        }
    }

    /// 只核对已知位置附近，不寻找也不移动时钟。
    pub fn supports(&self, sample: &[f32], start: f64, origin: f64) -> bool {
        #[cfg(test)]
        if self.accept_all {
            return true;
        }
        let center = ((start - origin) * RATE as f64).round_ties_even() as i64;
        let radius = (0.12 * RATE as f64).round_ties_even() as i64;
        let size = sample.len() as i64;
        if center < radius || center + size + radius > self.reference.len() as i64 {
            return false;
        }
        let norm = norm(sample);
        if norm < 0.02 {
            return false;
        }
        let left = (center - radius) as usize;
        let right = (center + size + radius) as usize;
        let scores = correlate_valid(&self.reference[left..right], sample);
        let Some((peak, &value)) = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))
        else {
            return false;
        };
        let peak = peak as i64;
        (peak - radius).abs() <= (0.004 * RATE as f64).round_ties_even() as i64
            && value >= 0.055 * norm
    }

    /// 在 `minimum_origin` 之后扫描签名。给定 `origin` 时只搜 ±0.23 s。
    pub fn match_sample(
        &self,
        sample: &[f32],
        start: f64,
        minimum_origin: f64,
        origin: Option<f64>,
    ) -> Option<f64> {
        #[cfg(test)]
        if self.accept_all {
            return None;
        }
        let size = sample.len() as i64;
        let norm = norm(sample);
        if norm < 0.02 {
            return None;
        }
        let mut left = 0i64;
        let mut right = (self.reference.len() as i64 - size + 1)
            .min(((start - minimum_origin) * RATE as f64).round_ties_even() as i64 + 1);
        if let Some(origin) = origin {
            let center = ((start - origin) * RATE as f64).round_ties_even() as i64;
            let reach = (0.23 * RATE as f64).round_ties_even() as i64;
            left = left.max(center - reach);
            right = right.min(center + reach + 1);
        }
        if right <= left {
            return None;
        }
        let (left, right) = (left as usize, right as usize);
        let reference = &self.reference[left..right + size as usize - 1];
        let raw = correlate_valid(reference, sample);
        let scores: Vec<f64> = raw.into_iter().map(|value| value / norm).collect();
        let Some((at, &score)) = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)) else {
            return None;
        };
        if score < if origin.is_some() { 0.128 } else { 0.157 } {
            return None;
        }
        if origin.is_none() {
            let half = RATE / 2;
            let before = at.saturating_sub(half);
            let earlier = scores[..before].iter().copied().fold(0.0f64, f64::max);
            let later = if at + half < scores.len() {
                scores[at + half..].iter().copied().fold(0.0f64, f64::max)
            } else {
                0.0
            };
            if score - earlier.max(later) < 0.037 {
                return None;
            }
        }
        Some(start - (left + at) as f64 / RATE as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(length: usize) -> Vec<f32> {
        signal_seed(length, 0x1234_5678)
    }

    fn signal_seed(length: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        (0..length)
            .map(|index| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = ((state >> 33) as f32 / (1u64 << 31) as f32) - 0.5;
                let tone = (index as f32 * 0.031).sin() * 0.6 + (index as f32 * 0.071).cos() * 0.3;
                tone + noise * 0.4
            })
            .collect()
    }

    #[test]
    fn filter_matches_scipy_on_a_fixed_signal() {
        // Reference values from scipy 1.17.1: sosfiltfilt(FILTER, x).astype(float32)
        // where x = [1, 0, -1, 0.5, ...]. The first samples pin the odd padding
        // and the steady-state initial conditions.
        let x: Vec<f32> = (0..64)
            .map(|index| ((index as f32) * 0.37).sin() + if index % 3 == 0 { 0.5 } else { 0.0 })
            .collect();
        let result = bandlimited(&x, RATE as u32);
        assert_eq!(result.len(), x.len());
        let expected = [
            -0.06401973f32,
            -0.17451537,
            0.23588938,
            0.93844,
            0.6420823,
            0.6121781,
            1.0035506,
            0.26817152,
        ];
        for (actual, expected) in result.iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 2e-6,
                "filter mismatch: {actual} vs {expected}"
            );
        }
        assert_eq!(encode(&x, RATE as u32).signs, "P0A/wB/gH/k=");
        // The bandpass removes DC: a constant input must filter to zero.
        let flat = bandlimited(&[0.8; 256], RATE as u32);
        let peak = flat
            .iter()
            .fold(0.0f32, |worst, value| worst.max(value.abs()));
        assert!(peak < 1e-4, "DC leaked through the bandpass: {peak}");
        // And the signs of a random tone are non-trivial.
        assert!(result.iter().any(|&value| value > 0.0));
        assert!(result.iter().any(|&value| value < 0.0));
    }

    #[test]
    fn correlate_points_at_the_matching_offset() {
        let reference: Vec<f32> = (0..32).map(|index| (index as f32 * 0.7).sin()).collect();
        let sample = reference[7..15].to_vec();
        let scores = correlate_valid(&reference, &sample);
        let peak = scores
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert_eq!(peak, 7);
    }

    #[test]
    fn encode_and_supports_and_match_align_a_masked_clip() {
        let rate = RATE as u32;
        let track = signal(12 * RATE);
        let probe = SongProbe::decode(&encode(&track, rate)).expect("encodes");
        // A masked clip between 3 s and 5 s in the track.
        let mask = signal_seed(2 * RATE, 0x9e37_79b9_7f4a_7c15);
        let clip: Vec<f32> = (0..2 * RATE)
            .map(|index| track[3 * RATE + index] * 0.35 + mask[index] * 0.75)
            .collect();
        let sample = bandlimited(&clip, rate);
        let scored = probe
            .match_sample(&sample, 63.0, 25.0, None)
            .expect("finds the clock");
        assert!((scored - 60.0).abs() < 0.005, "aligned={scored}");
        let noise = signal_seed(2 * RATE, 0xdead_beef_cafe_f00d);
        assert!(probe
            .match_sample(&bandlimited(&noise, rate), 63.0, 25.0, None)
            .is_none());
        // supports only accepts the predicted position.
        let exact = bandlimited(&track[10_000..21_000], rate);
        assert!(probe.supports(&exact, 32.0, 30.0));
        assert!(!probe.supports(&exact, 32.0, 30.05));
        assert!(!probe.supports(&vec![0.0; exact.len()], 32.0, 30.0));
    }
}
