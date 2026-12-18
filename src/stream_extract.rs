//! 上游 `native/stream/stream.cpp` 里 `Extractor` 的逐行移植——**增量**指纹前端。
//!
//! 与 `fingerprint::Analyzer` 的区别就是成本模型：那边的 `hashes()` 每拍把整个
//! 窗口重算一遍，这里每个样本只进环形缓冲一次，每凑满 512 个就出一帧、每帧只
//! 参与一次配对发射。于是查询成本与窗口长度脱钩——现场 `search_ms last 1333`
//! 那类数字就是「整窗重算」的直接后果。
//!
//! 常数（全部来自上游，勿改）：`rate = 11025`、`fft = 512`、`hop = 256`、
//! `peak_count = 2`、频带 `9..=184`（约 194–3960 Hz）、局部极大门
//! `power >= 最大功率 * 0.015`、同帧峰间距 `< 4` 视为同一个峰。
//!
//! 两条发射带（上游注释原文）：一对哈希在**它的局部目标带**到来时就算定稿，
//! 后面互不重叠的第二带再补一个分离度更好的键；两者都不等调度窗口，也不回改
//! 已经发出去的键。

#![allow(dead_code)] // 还没接进识别链路：先与上游 dylib 对拍，再接进 `probe_pass`。

use std::collections::VecDeque;
use std::f64::consts::PI;

pub const RATE: u32 = 11025;
pub const FFT: usize = 512;
pub const HOP: usize = 256;
pub(crate) const PEAK_COUNT: usize = 2;
pub(crate) const MIN_PAIR: usize = 2;
pub(crate) const MAX_PAIR: usize = 6;
/// 上游 `stream.cpp` 的 `fanout`：每帧对最多向两条频带各发一个键。
pub(crate) const FANOUT: usize = 2;

/// 一条已定稿的指纹。`anchor` 与 `end` 都是**帧号**（`anchor * HOP` 是样本位置）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub hash: u32,
    pub anchor: i64,
    pub end: i64,
}

#[derive(Clone, Copy, Debug)]
struct Peak {
    frequency: u16,
    power: f64,
}

impl Peak {
    const SILENT: Self = Self {
        frequency: 0,
        power: 0.0,
    };
}

/// One analysis frame keeps at most `PEAK_COUNT` selected peaks in a fixed
/// array: the extractor emits a frame every hop, so a `Vec` per frame would
/// allocate on the hot path.
#[derive(Clone, Copy, Debug)]
struct Frame {
    number: i64,
    peaks: [Peak; PEAK_COUNT],
    count: usize,
}

/// Local maxima are searched in bins `9..185`, so at most 176 candidates can
/// be collected before sorting.
const PEAK_CANDIDATES: usize = 185 - 9;

#[derive(Clone, Copy)]
struct Complex {
    real: f64,
    imaginary: f64,
}

impl Complex {
    const ZERO: Self = Self {
        real: 0.0,
        imaginary: 0.0,
    };

    fn new(real: f64, imaginary: f64) -> Self {
        Self { real, imaginary }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.real + other.real, self.imaginary + other.imaginary)
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.real - other.real, self.imaginary - other.imaginary)
    }

    fn mul(self, other: Self) -> Self {
        Self::new(
            self.real * other.real - self.imaginary * other.imaginary,
            self.real * other.imaginary + self.imaginary * other.real,
        )
    }

    fn norm(self) -> f64 {
        self.real * self.real + self.imaginary * self.imaginary
    }

    fn unit(angle: f64) -> Self {
        Self::new(angle.cos(), angle.sin())
    }
}

/// 与上游同序的迭代式 radix-2 FFT：先位反转置换，再逐级蝶形。
///
/// 运算顺序与 C++ 版本一致（`w *= step` 逐次累乘，而不是每次重算三角函数），
/// 所以同一段 PCM 上的结果是可逐位比较的——这正是拿 dylib 当 oracle 的前提。
fn fft(values: &mut [Complex; FFT]) {
    let mut j = 0usize;
    for i in 1..FFT {
        let mut bit = FFT >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            values.swap(i, j);
        }
    }
    let mut length = 2usize;
    while length <= FFT {
        let step = Complex::unit(-2.0 * PI / length as f64);
        let mut first = 0usize;
        while first < FFT {
            let mut w = Complex::new(1.0, 0.0);
            for offset in 0..length / 2 {
                let a = values[first + offset];
                let b = values[first + offset + length / 2].mul(w);
                values[first + offset] = a.add(b);
                values[first + offset + length / 2] = a.sub(b);
                w = w.mul(step);
            }
            first += length;
        }
        length <<= 1;
    }
}

/// 增量指纹前端。一条音频视图一个实例。
pub struct Extractor {
    pcm: [f32; FFT],
    hann: [f64; FFT],
    frames: VecDeque<Frame>,
    seen: i64,
    next: i64,
}

impl Default for Extractor {
    fn default() -> Self {
        Self::new()
    }
}

impl Extractor {
    pub fn new() -> Self {
        let hann = std::array::from_fn(|index| {
            0.5 - 0.5 * (2.0 * PI * (index + 1) as f64 / (FFT + 1) as f64).cos()
        });
        Self {
            pcm: [0.0; FFT],
            hann,
            frames: VecDeque::new(),
            seen: 0,
            next: 0,
        }
    }

    /// 已经吃进去多少样本。会话用它换算「当前位置」。
    pub fn seen(&self) -> i64 {
        self.seen
    }

    pub fn reset(&mut self) {
        self.seen = 0;
        self.next = 0;
        self.frames.clear();
        self.pcm = [0.0; FFT];
    }

    /// 喂样本，新定稿的指纹立刻通过 `sink` 交出去（不排队、不等窗口）。
    pub fn push<F: FnMut(Fingerprint)>(&mut self, samples: &[f32], mut sink: F) {
        for sample in samples {
            // 上游在这里抛异常；我们丢样本更合适——一条 NaN 不该让整条频道停机。
            if !sample.is_finite() {
                continue;
            }
            self.pcm[(self.seen as usize) % FFT] = *sample;
            self.seen += 1;
            if self.seen == self.next + FFT as i64 {
                let frame = self.frame();
                self.frames.push_back(frame);
                self.emit(&mut sink);
                self.next += HOP as i64;
            }
        }
    }

    fn frame(&self) -> Frame {
        let mut values = [Complex::ZERO; FFT];
        for (offset, slot) in values.iter_mut().enumerate() {
            let sample = self.pcm[(self.next as usize + offset) % FFT];
            *slot = Complex::new(f64::from(sample) * self.hann[offset], 0.0);
        }
        fft(&mut values);
        let mut power = [0f64; FFT / 2 + 1];
        let mut largest = 0f64;
        for bin in 8..=185 {
            power[bin] = values[bin].norm();
            largest = largest.max(power[bin]);
        }
        let mut choices = [Peak::SILENT; PEAK_CANDIDATES];
        let mut choice_count = 0usize;
        if largest > 1e-14 {
            for bin in 9..185 {
                if power[bin] >= power[bin - 1]
                    && power[bin] > power[bin + 1]
                    && power[bin] >= largest * 0.015
                {
                    choices[choice_count] = Peak {
                        frequency: bin as u16,
                        power: power[bin],
                    };
                    choice_count += 1;
                }
            }
        }
        choices[..choice_count].sort_by(|a, b| {
            b.power
                .partial_cmp(&a.power)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.frequency.cmp(&b.frequency))
        });
        let mut peaks = [Peak::SILENT; PEAK_COUNT];
        let mut peak_count = 0usize;
        for peak in &choices[..choice_count] {
            let close = peaks[..peak_count]
                .iter()
                .any(|held| (i32::from(peak.frequency) - i32::from(held.frequency)).abs() < 4);
            if !close {
                peaks[peak_count] = *peak;
                peak_count += 1;
            }
            if peak_count == PEAK_COUNT {
                break;
            }
        }
        Frame {
            number: self.next / HOP as i64,
            peaks,
            count: peak_count,
        }
    }

    fn emit<F: FnMut(Fingerprint)>(&mut self, sink: &mut F) {
        for (low, high) in [(MIN_PAIR, 3usize), (4, MAX_PAIR)] {
            if self.frames.len() <= high {
                continue;
            }
            let start = self.frames.len() - high - 1;
            let first = self.frames[start];
            let mut best = Peak::SILENT;
            let mut target: i64 = -1;
            for delta in low..=high {
                let frame = &self.frames[start + delta];
                for peak in &frame.peaks[..frame.count] {
                    let time = frame.number;
                    let better = peak.power > best.power
                        || (peak.power == best.power
                            && target >= 0
                            && (time, peak.frequency) < (target, best.frequency));
                    if better {
                        best = *peak;
                        target = time;
                    }
                }
            }
            if target < 0 {
                continue;
            }
            for peak in &first.peaks[..first.count] {
                let hash = (u32::from(peak.frequency) << 16)
                    | (u32::from(best.frequency) << 8)
                    | u32::try_from(target - first.number).unwrap_or(0);
                sink(Fingerprint {
                    hash,
                    anchor: first.number,
                    end: target,
                });
            }
        }
        if self.frames.len() > MAX_PAIR {
            self.frames.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tones(rate: u32, seconds: f64, frequencies: &[f64]) -> Vec<f32> {
        let count = (f64::from(rate) * seconds) as usize;
        (0..count)
            .map(|index| {
                let time = index as f64 / f64::from(rate);
                let value: f64 = frequencies
                    .iter()
                    .map(|hz| (2.0 * PI * hz * time).sin())
                    .sum();
                (value / frequencies.len() as f64 * 0.5) as f32
            })
            .collect()
    }

    #[test]
    fn a_steady_tone_produces_fingerprints_on_the_frame_grid() {
        let samples = tones(RATE, 1.5, &[440.0, 1200.0, 2400.0]);
        let mut extractor = Extractor::new();
        let mut prints = Vec::new();
        extractor.push(&samples, |print| prints.push(print));
        assert!(!prints.is_empty(), "稳定音调必须有指纹");
        assert!(
            prints
                .iter()
                .all(|print| print.anchor >= 0 && print.end >= print.anchor),
            "锚点与终点必须单调"
        );
        assert!(
            prints
                .iter()
                .all(|print| print.end - print.anchor <= MAX_PAIR as i64),
            "配对不跨过窗口"
        );
        // 两条带各自按锚点前进，但第二带要等 `frames.len() > MAX_PAIR` 才开张，
        // 所以整体序列是交错的；能保证的是「每个锚点第一次出现的顺序不倒退」。
        let mut seen = std::collections::BTreeSet::new();
        let firsts: Vec<i64> = prints
            .iter()
            .map(|print| print.anchor)
            .filter(|anchor| seen.insert(*anchor))
            .collect();
        assert!(
            firsts.windows(2).all(|pair| pair[0] <= pair[1]),
            "锚点首次出现必须递增"
        );
        assert!(extractor.seen() as usize >= samples.len(), "样本全部吃过");
    }

    #[test]
    fn one_frame_never_exceeds_the_fixed_peak_slots() {
        let samples = tones(
            RATE,
            0.4,
            &[300.0, 700.0, 1100.0, 1500.0, 2000.0, 2600.0, 3200.0, 3800.0],
        );
        let mut extractor = Extractor::new();
        extractor.push(&samples, |_| {});
        assert!(!extractor.frames.is_empty(), "稳定音调应产生分析帧");
        for frame in &extractor.frames {
            assert!(frame.count <= PEAK_COUNT);
            assert!(frame.peaks[..frame.count]
                .iter()
                .all(|peak| peak.frequency >= 9 && peak.frequency < 185));
        }
    }

    #[test]
    fn silence_produces_nothing() {
        let mut extractor = Extractor::new();
        let mut count = 0usize;
        extractor.push(&[0.0; 11_025], |_| count += 1);
        assert_eq!(count, 0, "静音不该产生任何指纹");
    }

    /// 增量前端的核心性质：喂法不影响结果。
    #[test]
    fn chunking_does_not_change_a_single_fingerprint() {
        let samples = tones(RATE, 1.2, &[300.0, 900.0, 1700.0, 3100.0]);
        let mut whole = Extractor::new();
        let mut expected = Vec::new();
        whole.push(&samples, |print| expected.push(print));

        let mut pieces = Extractor::new();
        let mut actual = Vec::new();
        for chunk in samples.chunks(137) {
            pieces.push(chunk, |print| actual.push(print));
        }
        assert_eq!(actual, expected, "137 样本一块地喂，结果必须逐条相同");
    }

    #[test]
    fn a_reset_restarts_the_frame_clock() {
        let samples = tones(RATE, 0.6, &[600.0, 1500.0]);
        let mut extractor = Extractor::new();
        extractor.push(&samples, |_| {});
        let seen = extractor.seen();
        assert!(seen > 0);
        extractor.reset();
        assert_eq!(extractor.seen(), 0);
        assert_eq!(extractor.next, 0);
        assert!(extractor.frames.is_empty());
    }
}

#[cfg(test)]
mod oracle {
    use super::*;

    /// 一次性对拍：`ORACLE_PCM` 指向原始 f32 文件时，把我们的指纹写成
    /// `hash anchor` 两份文本，交给外部脚本与上游 dylib 的索引逐行 diff。
    #[test]
    fn dump_for_oracle() {
        let Ok(path) = std::env::var("ORACLE_PCM") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("pcm");
        let samples: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        let mut extractor = Extractor::new();
        let mut lines = Vec::new();
        extractor.push(&samples, |print| {
            lines.push(format!("{} {}", print.hash, print.anchor))
        });
        std::fs::write(
            std::env::var("ORACLE_OUT").unwrap_or_else(|_| "/tmp/ours.txt".into()),
            lines.join("\n") + "\n",
        )
        .expect("write");
    }
}
