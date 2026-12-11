// Landmark extraction follows GameSub's vendored audfprint analyzer.
// See THIRD_PARTY.md for the upstream notices.
use std::f64::consts::TAU;

pub const HOP: usize = 256;
const FFT: usize = 512;
const BINS: usize = FFT / 2;

pub fn speech_band(samples: &[f32], rate: u32) -> Vec<f32> {
    let smoothing = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / rate as f32).exp();
    let remove_bass = smoothing(280.0);
    let remove_treble = smoothing(3500.0f32.min(rate as f32 * 0.45));
    let (mut bass, mut voice) = (0.0, 0.0);
    samples
        .iter()
        .map(|&sample| {
            bass += remove_bass * (sample - bass);
            voice += remove_treble * (sample - bass - voice);
            voice
        })
        .collect()
}

pub struct Analyzer {
    window: [f64; FFT],
    gaussian: [f64; BINS],
    roots: [(f64, f64); BINS],
}

impl Analyzer {
    pub fn new() -> Self {
        Self {
            window: std::array::from_fn(|index| {
                0.5 - 0.5 * (TAU * (index + 1) as f64 / (FFT + 1) as f64).cos()
            }),
            gaussian: std::array::from_fn(|distance| {
                (-0.5 * (distance as f64 / 30.0).powi(2)).exp()
            }),
            roots: std::array::from_fn(|index| {
                let (sine, cosine) = (-TAU * index as f64 / FFT as f64).sin_cos();
                (cosine, sine)
            }),
        }
    }

    pub fn hashes(&self, samples: &[f32], density: f64) -> Vec<(i32, u32)> {
        if samples.len() < FFT {
            return Vec::new();
        }
        let mut spectrum: Vec<_> = (0..=samples.len() / HOP)
            .map(|frame| self.spectrum(samples, frame * HOP))
            .collect();

        let maximum = spectrum.iter().flatten().copied().fold(0.0, f64::max);
        if maximum == 0.0 {
            return Vec::new();
        }
        let floor = maximum / 1e6;
        let mut sum = 0.0;
        for magnitude in spectrum.iter_mut().flatten() {
            *magnitude = magnitude.max(floor).ln();
            sum += *magnitude;
        }
        let mean = sum / (spectrum.len() * (BINS + 1)) as f64;
        let mut history = [0.0; BINS];
        let mut previous = [0.0; BINS];
        for frame in &mut spectrum {
            for bin in 0..BINS {
                let level = frame[bin] - mean;
                history[bin] = level - previous[bin] + 0.98 * history[bin];
                previous[bin] = level;
                frame[bin] = history[bin];
            }
        }

        let decay = 1.0 - 0.01 * density * (HOP as f64 / 352.8).sqrt() / 35.0;
        let peaks = self.prune(&spectrum, decay);
        let mut output = Vec::new();
        for (frame, bins) in peaks.iter().enumerate() {
            for &first in bins {
                let mut pairs = 0;
                'targets: for (distance, targets) in
                    peaks[frame..].iter().enumerate().take(63).skip(2)
                {
                    for &second in targets {
                        if first.abs_diff(second) < 31 {
                            let delta = (second as i32 - first as i32) as u32 & 63;
                            output.push((
                                frame as i32,
                                ((first as u32) << 12) | (delta << 6) | distance as u32,
                            ));
                            pairs += 1;
                            if pairs == 3 {
                                break 'targets;
                            }
                        }
                    }
                }
            }
        }
        output
    }

    pub(crate) fn magnitude_frame(&self, samples: &[f32], center: usize) -> [f64; BINS] {
        let full = self.spectrum(samples, center);
        std::array::from_fn(|bin| full[bin])
    }

    /// Real power spectrum of 512 time samples. Used by the short police templates.
    pub(crate) fn power(&self, input: &[f64; FFT]) -> [f64; BINS + 1] {
        let mut values = [(0.0, 0.0); FFT];
        for (offset, sample) in input.iter().enumerate() {
            let reversed = offset.reverse_bits() >> (usize::BITS - FFT.ilog2());
            values[reversed].0 = *sample;
        }
        self.transform(&mut values);
        std::array::from_fn(|bin| {
            let (real, imaginary) = values[bin];
            real * real + imaginary * imaginary
        })
    }

    fn spectrum(&self, samples: &[f32], center: usize) -> [f64; BINS + 1] {
        let mut values = [(0.0, 0.0); FFT];
        for (offset, weight) in self.window.iter().enumerate() {
            let source = center as isize + offset as isize - HOP as isize;
            let source = if source < 0 {
                -source as usize
            } else if source as usize >= samples.len() {
                2 * (samples.len() - 1) - source as usize
            } else {
                source as usize
            };
            let reversed = offset.reverse_bits() >> (usize::BITS - FFT.ilog2());
            values[reversed].0 = f64::from(samples[source]) * weight;
        }
        self.transform(&mut values);
        std::array::from_fn(|bin| {
            let (real, imaginary) = values[bin];
            real.hypot(imaginary)
        })
    }

    fn transform(&self, values: &mut [(f64, f64); FFT]) {
        for power in 1..=FFT.ilog2() {
            let size = 1 << power;
            let half = size / 2;
            for group in values.chunks_exact_mut(size) {
                for index in 0..half {
                    let (a, b) = group[index];
                    let (x, y) = group[half + index];
                    let (u, v) = self.roots[index * FFT / size];
                    let real = x * u - y * v;
                    let imaginary = x * v + y * u;
                    group[index] = (a + real, b + imaginary);
                    group[half + index] = (a - real, b - imaginary);
                }
            }
        }
    }

    fn prune(&self, spectrum: &[[f64; BINS + 1]], decay: f64) -> Vec<Vec<usize>> {
        let mut first = [f64::NEG_INFINITY; BINS];
        for frame in spectrum.iter().take(10) {
            for (value, &magnitude) in first.iter_mut().zip(frame) {
                *value = value.max(magnitude);
            }
        }
        let mut threshold = self.envelope(&first);
        let mut peaks = Vec::with_capacity(spectrum.len());
        for frame in spectrum {
            let mut selected: Vec<_> = local_peaks(frame)
                .filter(|&bin| frame[bin] > threshold[bin])
                .collect();
            selected.sort_unstable_by(|&a, &b| frame[b].total_cmp(&frame[a]).then(b.cmp(&a)));
            selected.truncate(5);
            for &bin in &selected {
                self.spread(&mut threshold, bin, frame[bin]);
            }
            threshold.iter_mut().for_each(|value| *value *= decay);
            peaks.push(selected);
        }

        threshold = self.envelope(&spectrum[spectrum.len() - 1]);
        for time in (0..peaks.len()).rev() {
            for bin in std::mem::take(&mut peaks[time]) {
                let value = spectrum[time][bin];
                if value >= threshold[bin] {
                    peaks[time].push(bin);
                    self.spread(&mut threshold, bin, value);
                    if let Some(next) = peaks.get_mut(time + 1) {
                        next.retain(|&following| following != bin);
                    }
                }
            }
            peaks[time].sort_unstable();
            threshold.iter_mut().for_each(|value| *value *= decay);
        }
        peaks
    }

    fn envelope(&self, spectrum: &[f64]) -> [f64; BINS] {
        let mut output = [0.0; BINS];
        for bin in local_peaks(spectrum) {
            self.spread(&mut output, bin, spectrum[bin]);
        }
        output
    }

    fn spread(&self, threshold: &mut [f64; BINS], bin: usize, value: f64) {
        for (other, threshold) in threshold.iter_mut().enumerate() {
            *threshold = threshold.max(value * self.gaussian[bin.abs_diff(other)]);
        }
    }
}

fn local_peaks(spectrum: &[f64]) -> impl Iterator<Item = usize> + '_ {
    (0..BINS).filter(|&bin| {
        (bin == 0 || spectrum[bin] >= spectrum[bin - 1])
            && (bin + 1 == BINS || spectrum[bin] > spectrum[bin + 1])
    })
}

// Centered, antialiased windowed sinc with the same Kaiser window and tap
// support as GameSub's default resample_poly path.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return input.to_vec();
    }
    let taps = filter(from, to);
    let (up, down) = ratio(from, to);
    (0..(input.len() as u64 * up).div_ceil(down))
        .map(|index| {
            let time = index * down;
            let (first, weights) = &taps[(time % up) as usize];
            let start = (time / up) as isize + first;
            weights
                .iter()
                .enumerate()
                .map(|(index, weight)| {
                    let source = start + index as isize;
                    input.get(source as usize).copied().unwrap_or(0.0) * weight
                })
                .sum()
        })
        .collect()
}

/// 把 `from` 降到 `to` 的分数比化成互质的上/下采样因子。
fn ratio(from: u32, to: u32) -> (u64, u64) {
    let mut a = from;
    let mut b = to;
    while b != 0 {
        (a, b) = (b, a % b);
    }
    (u64::from(to / a), u64::from(from / a))
}

/// 分数比的 polyphase 系数，按 (from, to) 缓存。
///
/// 每一相单独归一到直流增益 1。整数倍降采样时那只相当于一次公共缩放；
/// 分数比时各相的抽头和并不相等（Kaiser 窗让它们差千分之几），用一个
/// 求和区间不对的公共常数会把整段信号压掉近 `up` 倍——48k→11025 实测
/// 幅度只剩 1/147。逐相归一既去掉这个增益错误，也顺手抹平相间纹波。
fn filter(from: u32, to: u32) -> std::sync::Arc<Vec<(isize, Vec<f32>)>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<Vec<(u32, u32, std::sync::Arc<Vec<(isize, Vec<f32>)>>)>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Some((_, _, taps)) = cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .find(|(a, b, _)| *a == from && *b == to)
    {
        return std::sync::Arc::clone(taps);
    }
    let taps: std::sync::Arc<Vec<(isize, Vec<f32>)>> = design(from, to).into();
    let mut cache = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((from, to, std::sync::Arc::clone(&taps)));
    taps
}

fn design(from: u32, to: u32) -> Vec<(isize, Vec<f32>)> {
    let cutoff = f64::from(to.min(from)) / f64::from(from);
    let radius = 10.0 / cutoff;
    let window_scale = bessel(5.0);
    let kernel = |distance: f64| {
        let phase = distance * cutoff * std::f64::consts::PI;
        let sinc = if phase == 0.0 {
            1.0
        } else {
            phase.sin() / phase
        };
        let window = bessel(5.0 * (1.0 - (distance / radius).powi(2)).max(0.0).sqrt());
        cutoff * sinc * window / window_scale
    };
    let (up, _down) = ratio(from, to);
    (0..up)
        .map(|phase| {
            let fraction = phase as f64 / up as f64;
            let first = (fraction - radius).ceil() as isize;
            let last = (fraction + radius).floor() as isize;
            let mut weights: Vec<f32> = (first..=last)
                .map(|tap| kernel(tap as f64 - fraction) as f32)
                .collect();
            let sum: f32 = weights.iter().sum();
            if sum.abs() > f32::EPSILON {
                for weight in &mut weights {
                    *weight /= sum;
                }
            }
            (first, weights)
        })
        .collect()
}

fn content_key(samples: &[f32]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for sample in samples.iter().step_by(8) {
        hash ^= sample.to_bits() as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ samples.len() as u64
}

struct SharedFeatures {
    resampled: std::collections::VecDeque<(u64, u32, u32, std::sync::Arc<[f32]>)>,
    hashes: std::collections::VecDeque<(u64, u64, std::sync::Arc<[(i32, u32)]>)>,
}

fn shared() -> &'static std::sync::Mutex<SharedFeatures> {
    static SHARED: std::sync::OnceLock<std::sync::Mutex<SharedFeatures>> =
        std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        std::sync::Mutex::new(SharedFeatures {
            resampled: std::collections::VecDeque::new(),
            hashes: std::collections::VecDeque::new(),
        })
    })
}

/// Reuse a resample when another channel just converted the same audio.
pub fn shared_resample(input: &[f32], from: u32, to: u32) -> std::sync::Arc<[f32]> {
    let key = content_key(input);
    let cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((_, _, _, audio)) = cache
        .resampled
        .iter()
        .find(|(found, source, target, _)| *found == key && *source == from && *target == to)
    {
        return std::sync::Arc::clone(audio);
    }
    drop(cache);
    let audio: std::sync::Arc<[f32]> = resample(input, from, to).into();
    let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    cache
        .resampled
        .push_front((key, from, to, std::sync::Arc::clone(&audio)));
    cache.resampled.truncate(8);
    audio
}

/// Reuse landmark hashes when the samples and density match a recent window.
pub fn shared_hashes(samples: &[f32], density: f64) -> std::sync::Arc<[(i32, u32)]> {
    let key = content_key(samples);
    let density_key = density.to_bits();
    let cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((_, _, hashes)) = cache
        .hashes
        .iter()
        .find(|(found, used, _)| *found == key && *used == density_key)
    {
        return std::sync::Arc::clone(hashes);
    }
    drop(cache);
    let analyzer = Analyzer::new();
    let hashes: std::sync::Arc<[(i32, u32)]> = analyzer.hashes(samples, density).into();
    let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    cache
        .hashes
        .push_front((key, density_key, std::sync::Arc::clone(&hashes)));
    cache.hashes.truncate(8);
    hashes
}

fn bessel(x: f64) -> f64 {
    let mut term = 1.0;
    let mut total = 1.0;
    for index in 1..=15 {
        term *= (x / (2.0 * f64::from(index))).powi(2);
        total += term;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, seconds: f64, frequency: f64) -> Vec<f32> {
        let count = (f64::from(rate) * seconds).round() as usize;
        (0..count)
            .map(|index| {
                let time = index as f64 / f64::from(rate);
                (2.0 * std::f64::consts::PI * frequency * time).sin() as f32
            })
            .collect()
    }

    #[test]
    fn a_fractional_resample_keeps_the_same_signal_as_the_integer_one() {
        // 端点原生率多半是 48k：从 48k 降到 11025 是 147/640 的分数比，而
        // 44.1k 是整 4 倍。两条路必须得到同一段信号，否则换采集率就等于换了
        // 一副指纹，同一段录音在两种机器上认不出来。
        let target = 11_025;
        let integer = resample(&sine(44_100, 1.0, 1000.0), 44_100, target);
        let fractional = resample(&sine(48_000, 1.0, 1000.0), 48_000, target);
        assert!((integer.len() as i64 - fractional.len() as i64).abs() <= 2);
        // 两边都还是同一段 1 kHz 正弦：能量对得上。
        let energy = |samples: &[f32]| -> f64 {
            let sum: f64 = samples
                .iter()
                .map(|value| f64::from(*value) * f64::from(*value))
                .sum();
            sum / samples.len() as f64
        };
        let expected = 0.5;
        assert!((energy(&integer) - expected).abs() < 0.02);
        assert!((energy(&fractional) - expected).abs() < 0.02);
        // 逐点差别很小（跳过两端：滤波器在边界处本来就是截断的）。
        let edge = integer.len() / 10;
        let mut worst = 0.0f32;
        for (left, right) in integer[edge..integer.len() - edge]
            .iter()
            .zip(fractional[edge..fractional.len() - edge].iter())
        {
            worst = worst.max((left - right).abs());
        }
        assert!(worst < 0.05, "worst sample difference {worst}");
    }
}
