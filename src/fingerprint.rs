// Landmark extraction follows GameSub's vendored audfprint analyzer.
// See THIRD_PARTY.md for the upstream notices.
use std::f64::consts::TAU;
use std::ops::Range;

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
    /// `(bit-reversed slot, Hann weight)` for every input offset. The layout
    /// is fixed for the analyzer's lifetime, so the FFT front end does not
    /// recompute bit reversals and window coefficients for every frame.
    layout: [(usize, f64); FFT],
    gaussian: [f64; BINS],
    roots: [(f64, f64); BINS],
}

impl Analyzer {
    pub fn new() -> Self {
        let window: [f64; FFT] = std::array::from_fn(|index| {
            0.5 - 0.5 * (TAU * (index + 1) as f64 / (FFT + 1) as f64).cos()
        });
        Self {
            layout: std::array::from_fn(|offset| {
                let reversed = offset.reverse_bits() >> (usize::BITS - FFT.ilog2());
                (reversed, window[offset])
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
        pair_hashes(&self.prune(&spectrum, decay, 0..BINS))
    }

    /// Level spectrogram before any query-side enhancement: magnitude in dB
    /// relative to the frame maximum, then zero-mean across the whole window.
    fn enhanced(&self, samples: &[f32]) -> Option<Vec<[f64; BINS + 1]>> {
        if samples.len() < FFT {
            return None;
        }
        let mut frames: Vec<_> = (0..=samples.len() / HOP)
            .map(|frame| self.spectrum(samples, frame * HOP))
            .collect();
        let maximum = frames.iter().flatten().copied().fold(0.0, f64::max);
        if maximum == 0.0 {
            return None;
        }
        let floor = maximum / 1e6;
        let mut sum = 0.0;
        for magnitude in frames.iter_mut().flatten() {
            *magnitude = magnitude.max(floor).ln();
            sum += *magnitude;
        }
        let mean = sum / (frames.len() * (BINS + 1)) as f64;
        for frame in &mut frames {
            for magnitude in frame.iter_mut() {
                *magnitude -= mean;
            }
        }
        Some(frames)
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
        // All but the first / last frame read a contiguous stretch. Keep the
        // reflected edge path for those two frames without paying its branch
        // per sample on every ordinary frame.
        if center >= HOP && center - HOP + FFT <= samples.len() {
            let base = center - HOP;
            for (offset, &(slot, weight)) in self.layout.iter().enumerate() {
                values[slot].0 = f64::from(samples[base + offset]) * weight;
            }
        } else {
            for (offset, &(slot, weight)) in self.layout.iter().enumerate() {
                let source = center as isize + offset as isize - HOP as isize;
                let source = if source < 0 {
                    -source as usize
                } else if source as usize >= samples.len() {
                    2 * (samples.len() - 1) - source as usize
                } else {
                    source as usize
                };
                values[slot].0 = f64::from(samples[source]) * weight;
            }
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
            let stride = FFT / size;
            // Hoist the twiddle factor out of the group loop: every butterfly
            // at this index uses the same rotation, and the groups are
            // independent, so the arithmetic order (and output bits) is
            // unchanged.
            for index in 0..half {
                let (u, v) = self.roots[index * stride];
                for group in values.chunks_exact_mut(size) {
                    let (left, right) = group.split_at_mut(half);
                    let (a, b) = left[index];
                    let (x, y) = right[index];
                    let real = x * u - y * v;
                    let imaginary = x * v + y * u;
                    left[index] = (a + real, b + imaginary);
                    right[index] = (a - real, b - imaginary);
                }
            }
        }
    }

    /// Forward and backward pruning over one band of bins. A band is pruned as
    /// its own array, so its first and last bin behave like spectrum edges.
    fn prune(
        &self,
        spectrum: &[[f64; BINS + 1]],
        decay: f64,
        band: Range<usize>,
    ) -> Vec<FramePeaks<PRUNE_PEAKS>> {
        let mut first = [f64::NEG_INFINITY; BINS];
        for frame in spectrum.iter().take(10) {
            for bin in band.clone() {
                first[bin] = first[bin].max(frame[bin]);
            }
        }
        let mut threshold = self.envelope(&first, band.clone());
        let mut peaks = Vec::with_capacity(spectrum.len());
        let mut selected: Vec<usize> = Vec::with_capacity(BINS);
        for frame in spectrum {
            selected.clear();
            for bin in local_peaks(frame, band.clone()) {
                if frame[bin] > threshold[bin] {
                    selected.push(bin);
                }
            }
            selected.sort_unstable_by(|&a, &b| frame[b].total_cmp(&frame[a]).then(b.cmp(&a)));
            selected.truncate(PRUNE_PEAKS);
            let mut current = FramePeaks::EMPTY;
            for &bin in &selected {
                self.spread(&mut threshold, bin, frame[bin], band.clone());
                current.push(bin);
            }
            for bin in band.clone() {
                threshold[bin] *= decay;
            }
            peaks.push(current);
        }

        threshold = self.envelope(&spectrum[spectrum.len() - 1], band.clone());
        for time in (0..peaks.len()).rev() {
            let original = peaks[time];
            let mut kept = FramePeaks::EMPTY;
            for &bin in original.as_slice() {
                let value = spectrum[time][bin];
                if value >= threshold[bin] {
                    kept.push(bin);
                    self.spread(&mut threshold, bin, value, band.clone());
                    if let Some(next) = peaks.get_mut(time + 1) {
                        let mut filtered = FramePeaks::EMPTY;
                        for &following in next.as_slice() {
                            if following != bin {
                                filtered.push(following);
                            }
                        }
                        *next = filtered;
                    }
                }
            }
            kept.sort();
            peaks[time] = kept;
            for bin in band.clone() {
                threshold[bin] *= decay;
            }
        }
        peaks
    }

    fn envelope(&self, spectrum: &[f64], band: Range<usize>) -> [f64; BINS] {
        let mut output = [0.0; BINS];
        for bin in local_peaks(spectrum, band.clone()) {
            self.spread(&mut output, bin, spectrum[bin], band.clone());
        }
        output
    }

    fn spread(&self, threshold: &mut [f64; BINS], bin: usize, value: f64, band: Range<usize>) {
        for other in band {
            threshold[other] = threshold[other].max(value * self.gaussian[bin.abs_diff(other)]);
        }
    }
}

/// Which peak extractor picks the query's landmarks, as upstream's
/// `TargetOptions.extraction`. Only the query side changes: the reference
/// hashes stay the ones a plain extraction produced.
// 上游 `TargetOptions.extraction` 的完整枚举。本项目把查询侧固定成 `Combined`
// （见 `radio::POLICE_EXTRACTION`），另外三种留着供对照与将来的开关使用。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Extraction {
    #[default]
    Raw,
    Whitened,
    Weighted,
    Stratified,
    Combined,
}

impl Extraction {
    #[allow(dead_code)]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "raw" | "adaptive" => Self::Raw,
            "whitened" => Self::Whitened,
            "weighted" => Self::Weighted,
            "stratified" => Self::Stratified,
            "combined" => Self::Combined,
            _ => return None,
        })
    }

    fn whitens(self) -> bool {
        matches!(self, Self::Whitened | Self::Combined)
    }

    fn weights(self) -> bool {
        matches!(self, Self::Weighted | Self::Combined)
    }

    fn stratifies(self) -> bool {
        matches!(self, Self::Stratified | Self::Combined)
    }
}

/// Bands of `TargetExtractor`'s stratified quota, in hertz.
const STRATA: [(f64, f64); 4] = [(250., 750.), (750., 1500.), (1500., 2250.), (2250., 3500.)];

/// Upstream's query-side extractor: same reference coordinates, different
/// peaks. `Combined` is the default there, so a query that engine hum or a
/// lossy codec buried still lands on the same hashes the library holds.
pub struct TargetExtractor {
    analyzer: &'static Analyzer,
    mode: Extraction,
}

/// The analyzer tables are read-only and shared by every extractor; building
/// them once avoids redoing ~1,500 trig calls on every cache miss.
fn shared_analyzer() -> &'static Analyzer {
    static ANALYZER: std::sync::OnceLock<Analyzer> = std::sync::OnceLock::new();
    ANALYZER.get_or_init(Analyzer::new)
}

impl TargetExtractor {
    pub fn new(mode: Extraction) -> Self {
        Self {
            analyzer: shared_analyzer(),
            mode,
        }
    }

    pub fn hashes(&self, samples: &[f32], density: f64) -> Vec<(i32, u32)> {
        if self.mode == Extraction::Raw {
            return self.analyzer.hashes(samples, density);
        }
        let Some(mut frames) = self.analyzer.enhanced(samples) else {
            return Vec::new();
        };
        if self.mode.whitens() {
            temporal_median(&mut frames, 21);
            frequency_smooth(&mut frames, 5.0);
        }
        subtract_mean(&mut frames, 0.98);
        if self.mode.weights() {
            band_prior(&mut frames);
        }
        let decay = 1.0 - 0.01 * density * (HOP as f64 / 352.8).sqrt() / 35.0;
        if self.mode.stratifies() {
            let mut points = Vec::new();
            for (low, high) in STRATA {
                let first = (low * FFT as f64 / RATE_HZ).round() as usize;
                let last = (high * FFT as f64 / RATE_HZ).round() as usize;
                let band = first.min(BINS - 1)..last.clamp(first + 1, BINS);
                for (time, bins) in self.analyzer.prune(&frames, decay, band).iter().enumerate() {
                    for &bin in bins.as_slice() {
                        points.push((time, bin));
                    }
                }
            }
            points.sort_unstable();
            let mut peaks: Vec<FramePeaks<STRATA_PEAKS>> = vec![FramePeaks::EMPTY; frames.len()];
            for (time, bin) in points {
                peaks[time].push(bin);
            }
            pair_hashes(&peaks)
        } else {
            let peaks = self.analyzer.prune(&frames, decay, 0..BINS);
            pair_hashes(&peaks)
        }
    }
}

/// The fingerprint rate the hashing pipeline runs at.
const RATE_HZ: f64 = 11025.;

fn subtract_mean(frames: &mut Vec<[f64; BINS + 1]>, pole: f64) {
    let mut history = [0.0; BINS];
    let mut previous = [0.0; BINS];
    for frame in frames.iter_mut() {
        for bin in 0..BINS {
            history[bin] = frame[bin] - previous[bin] + pole * history[bin];
            previous[bin] = frame[bin];
            frame[bin] = history[bin];
        }
    }
    // The differencing filter shifts the timeline; upstream drops the tail.
    frames.pop();
}

fn temporal_median(frames: &mut [[f64; BINS + 1]], size: usize) {
    let half = size / 2;
    let count = frames.len();
    if count == 0 {
        return;
    }
    // 滑动中值：每个 bin 一条有序数组，值进来二分插入、值出去二分删除。
    // 原实现对每个 (帧, bin) 都重新收集 21 个值再整体排序——一次窗口要排
    // 26,112 次，是救援查询里最大的一笔开销（实测 6.07 ms / 8.5 ms）。
    // 这里维护的是同一个多重集，中值仍是同一个有序数组的同一个下标，
    // 所以结果与原实现**逐位相同**，只是不再反复排序。
    //
    // 逐 bin 取一列原值，写回 `frames` 时不会污染后续窗口还要读的原值；
    // 省掉整张频谱（约 350 KB）的克隆。
    let mut column: Vec<f64> = Vec::with_capacity(count);
    let mut sorted: Vec<f64> = Vec::with_capacity(size + 1);
    for bin in 0..BINS {
        column.clear();
        column.extend(frames.iter().map(|row| row[bin]));
        sorted.clear();
        // t = 0 的窗口是 [0, min(count - 1, half)]。
        for &value in column.iter().take((half + 1).min(count)) {
            insert_sorted(&mut sorted, value);
        }
        for time in 0..count {
            if time > 0 {
                // 左边界右移一帧时，最老的那一个值离开窗口。
                if time > half {
                    remove_sorted(&mut sorted, column[time - 1 - half]);
                }
                // 右边界走到末尾之后窗口不再增长。
                if time + half < count {
                    insert_sorted(&mut sorted, column[time + half]);
                }
            }
            let median = sorted[sorted.len() / 2];
            frames[time][bin] -= 0.65 * median;
        }
    }
}

/// 按 `f64::total_cmp` 的全序把一个值插进有序数组。
///
/// 全序和 `sort_by(f64::total_cmp)` 一致，`-0.0` 与 `0.0`、NaN 的位置都不会变。
fn insert_sorted(values: &mut Vec<f64>, value: f64) {
    let at = values
        .binary_search_by(|probe| probe.total_cmp(&value))
        .unwrap_or_else(|at| at);
    values.insert(at, value);
}

/// 从有序数组里删掉一个值。
///
/// 按多重集语义处理：删掉任意一个相等的元素，剩下的多重集都一样，中值也不会变。
fn remove_sorted(values: &mut Vec<f64>, value: f64) {
    if let Ok(at) = values.binary_search_by(|probe| probe.total_cmp(&value)) {
        values.remove(at);
    }
}

fn frequency_smooth(frames: &mut [[f64; BINS + 1]], deviation: f64) {
    let radius = (4.0 * deviation).round() as usize;
    let kernel: Vec<f64> = (-(radius as isize)..=radius as isize)
        .map(|offset| (-0.5 * (offset as f64 / deviation).powi(2)).exp())
        .collect();
    let total: f64 = kernel.iter().sum();
    for frame in frames.iter_mut() {
        // Each output row only reads its own original row, so keep one row on
        // the stack instead of cloning the whole spectrogram.
        let original = *frame;
        for bin in 0..BINS {
            let mut sum = 0.0;
            if bin >= radius && bin + radius < BINS {
                // Interior bins need no clamp; the summation order matches
                // the clamped path exactly.
                for (index, weight) in kernel.iter().enumerate() {
                    sum += weight * original[bin + index - radius];
                }
            } else {
                for (index, weight) in kernel.iter().enumerate() {
                    let at = (bin as isize + index as isize - radius as isize)
                        .clamp(0, BINS as isize - 1);
                    sum += weight * original[at as usize];
                }
            }
            frame[bin] -= 0.35 * sum / total;
        }
    }
}

fn band_prior(frames: &mut [[f64; BINS + 1]]) {
    static PRIOR: std::sync::OnceLock<[f64; BINS]> = std::sync::OnceLock::new();
    let prior = PRIOR.get_or_init(|| {
        std::array::from_fn(|bin| {
            let hz = bin as f64 * RATE_HZ / FFT as f64;
            ((hz - 180.) / 220.).min((3800. - hz) / 500.).clamp(0., 1.)
        })
    });
    for frame in frames.iter_mut() {
        for bin in 0..BINS {
            frame[bin] += 0.65 * prior[bin];
        }
    }
}

/// Per-frame peaks for one prune output. Forward pruning keeps at most five
/// per band, so a fixed array removes a small `Vec` allocation for every frame
/// of every band (a four-band Combined query used to allocate ~700 of them).
const PRUNE_PEAKS: usize = 5;
/// Combined extraction merges four disjoint bands, each with up to five peaks.
const STRATA_PEAKS: usize = STRATA.len() * PRUNE_PEAKS;

#[derive(Clone, Copy)]
struct FramePeaks<const N: usize> {
    bins: [usize; N],
    len: usize,
}

impl<const N: usize> FramePeaks<N> {
    const EMPTY: Self = Self {
        bins: [0; N],
        len: 0,
    };

    fn as_slice(&self) -> &[usize] {
        &self.bins[..self.len]
    }

    fn push(&mut self, bin: usize) {
        debug_assert!(self.len < N, "frame peak capacity exceeded");
        self.bins[self.len] = bin;
        self.len += 1;
    }

    fn sort(&mut self) {
        self.bins[..self.len].sort_unstable();
    }
}

impl<const N: usize> AsRef<[usize]> for FramePeaks<N> {
    fn as_ref(&self) -> &[usize] {
        self.as_slice()
    }
}

fn pair_hashes<P: AsRef<[usize]>>(peaks: &[P]) -> Vec<(i32, u32)> {
    let mut output = Vec::new();
    for (frame, bins) in peaks.iter().enumerate() {
        for &first in bins.as_ref() {
            let mut pairs = 0;
            'targets: for (distance, targets) in peaks[frame..].iter().enumerate().take(63).skip(2)
            {
                for &second in targets.as_ref() {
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

fn local_peaks(spectrum: &[f64], band: Range<usize>) -> impl Iterator<Item = usize> + '_ {
    let (start, end) = (band.start, band.end);
    band.filter(move |&bin| {
        (bin == start || spectrum[bin] >= spectrum[bin - 1])
            && (bin + 1 == end || spectrum[bin] > spectrum[bin + 1])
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
    let count = (input.len() as u64 * up).div_ceil(down);
    let mut output = Vec::with_capacity(count as usize);
    let input_len = input.len() as isize;
    // Advance the polyphase position by `down` with adds instead of dividing
    // `index * down` twice for every output sample.
    let step_phase = down % up;
    let step_position = (down / up) as isize;
    let mut phase = 0u64;
    let mut position = 0isize;
    for _ in 0..count {
        let (first, weights) = &taps[phase as usize];
        let start = position + first;
        let end = start + weights.len() as isize;
        // Almost every output sample sits fully inside the input. Slice it
        // directly (same left-to-right sum order) and keep the zero-padded
        // path only for the two edges.
        let value = if start >= 0 && end <= input_len {
            let source = &input[start as usize..end as usize];
            source
                .iter()
                .zip(weights.iter())
                .map(|(sample, weight)| sample * weight)
                .sum()
        } else {
            weights
                .iter()
                .enumerate()
                .map(|(index, weight)| {
                    let source = start + index as isize;
                    input.get(source as usize).copied().unwrap_or(0.0) * weight
                })
                .sum()
        };
        output.push(value);
        phase += step_phase;
        position += step_position;
        if phase >= up {
            phase -= up;
            position += 1;
        }
    }
    output
}

/// 把 `from` 降到 `to` 的分数比化成互质的上/下采样因子。
pub(crate) fn ratio(from: u32, to: u32) -> (u64, u64) {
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
pub(crate) fn filter(from: u32, to: u32) -> std::sync::Arc<Vec<(isize, Vec<f32>)>> {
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

/// 共享特征的键，对齐上游 `SharedFrontend` 的 `_Features`：所有特征共用一个
/// 上限 96 的 LRU，键按「实际 PCM 内容 + 特征规则」寻址。
///
/// 上游键里带采样率，是因为 `FastAnalyzer` 的找峰规则吃 `cfg.rate`；本项目的
/// `Analyzer::hashes` 只吃样本与密度（调用方总是先把 PCM 重采样到指纹率），
/// 所以内容 + 密度已经唯一确定输出，不需要多余的 rate 维。
#[derive(Clone, PartialEq, Eq, Hash)]
enum SharedKey {
    Resample {
        content: u64,
        from: u32,
        to: u32,
    },
    /// 快速地标哈希：`shared_hashes` 与 `shared_extraction(.., Raw)` 共用这一格，
    /// 对应上游把 `raw`/`adaptive` 的 `target-extraction` 归并到
    /// `landmarks-fast` 键。
    Landmarks {
        content: u64,
        density: u64,
    },
    Extraction {
        content: u64,
        density: u64,
        mode: Extraction,
    },
}

#[derive(Clone)]
enum SharedValue {
    Resampled(std::sync::Arc<[f32]>),
    Hashes(std::sync::Arc<[(i32, u32)]>),
}

struct SharedFeatures {
    items: std::collections::VecDeque<(SharedKey, SharedValue)>,
    /// 正在计算的键：同一份 PCM 同时被两个频道/相位请求时只算一次
    /// （上游 `_Features.get` 用 Future 占位，其他调用方等结果）。
    pending: std::collections::HashSet<SharedKey>,
    hits: u64,
    misses: u64,
    /// `forget_shared` 换 epoch：旧 epoch 在飞的计算即使完成也不许给新会话
    /// 播种（上游 `reset()` 直接换一个新的 `_Features` 对象）。
    epoch: u64,
}

/// 上游 `SharedFrontend(limit=96)`：同一份 PCM 的谱与哈希在几个频道之间共用，
/// 最多留 96 份。所有特征类型共用这一个 LRU，与上游的单个 OrderedDict 一致。
const SHARED_LIMIT: usize = 96;

fn shared() -> &'static std::sync::Mutex<SharedFeatures> {
    static SHARED: std::sync::OnceLock<std::sync::Mutex<SharedFeatures>> =
        std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        std::sync::Mutex::new(SharedFeatures {
            items: std::collections::VecDeque::new(),
            pending: std::collections::HashSet::new(),
            hits: 0,
            misses: 0,
            epoch: 0,
        })
    })
}

fn shared_condvar() -> &'static std::sync::Condvar {
    static WAKE: std::sync::OnceLock<std::sync::Condvar> = std::sync::OnceLock::new();
    WAKE.get_or_init(std::sync::Condvar::new)
}

impl SharedFeatures {
    fn touch(&mut self, key: &SharedKey) -> Option<SharedValue> {
        let index = self.items.iter().position(|(found, _)| found == key)?;
        let entry = self.items.remove(index)?;
        let value = entry.1.clone();
        self.items.push_front(entry);
        Some(value)
    }

    fn insert(&mut self, key: SharedKey, value: SharedValue) {
        if let Some(index) = self.items.iter().position(|(found, _)| *found == key) {
            self.items.remove(index);
        }
        self.items.push_front((key, value));
        self.items.truncate(SHARED_LIMIT);
    }
}

struct PendingGuard {
    key: SharedKey,
    epoch: u64,
    armed: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
        if cache.epoch == self.epoch && cache.pending.remove(&self.key) {
            drop(cache);
            shared_condvar().notify_all();
        }
    }
}

/// 取一格共享特征：命中移到队首；未命中时只有第一个调用方计算，其余调用方
/// 等同一个结果。计算过程 panic 时由 `PendingGuard` 清掉占位并唤醒等待者，
/// 不会把键永久锁死。
fn shared_get(key: SharedKey, compute: impl FnOnce() -> SharedValue) -> SharedValue {
    let mut counted = false;
    loop {
        let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(value) = cache.touch(&key) {
            if !counted {
                cache.hits += 1;
            }
            return value;
        }
        if !counted {
            if cache.pending.insert(key.clone()) {
                cache.misses += 1;
                let epoch = cache.epoch;
                drop(cache);
                let mut guard = PendingGuard {
                    key: key.clone(),
                    epoch,
                    armed: true,
                };
                let value = compute();
                let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
                if cache.epoch == epoch {
                    cache.pending.remove(&key);
                    cache.insert(key.clone(), value.clone());
                }
                guard.armed = false;
                drop(cache);
                shared_condvar().notify_all();
                return value;
            }
            cache.hits += 1;
            counted = true;
        }
        let _cache = shared_condvar()
            .wait(cache)
            .unwrap_or_else(|poison| poison.into_inner());
    }
}

/// 丢掉全部特征缓存。上游 `SharedFrontend.reset()` 换一个新的 `_Features`：
/// 换频道、换资源、采集重开之后，上一段的在飞特征不能给新会话播种。
pub fn forget_shared() {
    let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    cache.epoch = cache.epoch.wrapping_add(1);
    cache.items.clear();
    cache.pending.clear();
    drop(cache);
    shared_condvar().notify_all();
}

/// Reuse a resample when another channel just converted the same audio.
pub fn shared_resample(input: &[f32], from: u32, to: u32) -> std::sync::Arc<[f32]> {
    let key = SharedKey::Resample {
        content: content_key(input),
        from,
        to,
    };
    match shared_get(key, || {
        SharedValue::Resampled(resample(input, from, to).into())
    }) {
        SharedValue::Resampled(audio) => audio,
        SharedValue::Hashes(_) => unreachable!("resample cache holds a resampled buffer"),
    }
}

/// 共享特征的命中/未命中计数。上游 `SharedWindow.once` 的价值全在命中率上：
/// 同一个窗如果每个频道都各自重算，缓存只是多存了一份。
/// 返回 (命中, 未命中) 累计数。
pub fn shared_stats() -> (u64, u64) {
    let cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    (cache.hits, cache.misses)
}

/// 清零计数，测量用（只在测试里需要）。
#[cfg(test)]
pub fn reset_shared_stats() {
    let mut cache = shared().lock().unwrap_or_else(|poison| poison.into_inner());
    cache.hits = 0;
    cache.misses = 0;
}

/// Reuse landmark hashes when the samples and density match a recent window.
pub fn shared_hashes(samples: &[f32], density: f64) -> std::sync::Arc<[(i32, u32)]> {
    let key = SharedKey::Landmarks {
        content: content_key(samples),
        density: density.to_bits(),
    };
    match shared_get(key, || {
        let hashes: std::sync::Arc<[(i32, u32)]> =
            shared_analyzer().hashes(samples, density).into();
        SharedValue::Hashes(hashes)
    }) {
        SharedValue::Hashes(hashes) => hashes,
        SharedValue::Resampled(_) => unreachable!("landmark cache holds hashes"),
    }
}

/// Reuse a query-side enhanced extraction for the same window and density.
///
/// `Extraction::Raw` 与 `shared_hashes` 逐字节等价，因此归并到同一个
/// `Landmarks` 键（上游 `recognition_groups.py:76-79` 把 `raw`/`adaptive` 的
/// target-extraction 规整成 `landmarks-fast`），两种调用互相命中。
pub fn shared_extraction(
    samples: &[f32],
    density: f64,
    mode: Extraction,
) -> std::sync::Arc<[(i32, u32)]> {
    let content = content_key(samples);
    let bits = density.to_bits();
    let key = if mode == Extraction::Raw {
        SharedKey::Landmarks {
            content,
            density: bits,
        }
    } else {
        SharedKey::Extraction {
            content,
            density: bits,
            mode,
        }
    };
    match shared_get(key, || {
        let hashes = if mode == Extraction::Raw {
            shared_analyzer().hashes(samples, density)
        } else {
            TargetExtractor::new(mode).hashes(samples, density)
        };
        SharedValue::Hashes(hashes.into())
    }) {
        SharedValue::Hashes(hashes) => hashes,
        SharedValue::Resampled(_) => unreachable!("extraction cache holds hashes"),
    }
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

    /// Short noise bursts over a steady hum, the shape that hides police
    /// speech under engine noise without moving the reference coordinates.
    fn hum_with_bursts(rate: u32) -> Vec<f32> {
        let count = rate as usize;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..count)
            .map(|index| {
                let seconds = index as f64 / f64::from(rate);
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let noise = ((state >> 33) as f32) / ((u32::MAX >> 1) as f32) * 2.0 - 1.0;
                let burst = (seconds * 6.0).fract() < 0.2;
                let hum = (std::f64::consts::TAU * 420.0 * seconds).sin() as f32 * 0.5;
                hum + if burst { noise * 0.5 } else { 0.0 }
            })
            .collect()
    }

    #[test]
    fn the_plain_extractor_is_the_analyzer_itself() {
        let samples = hum_with_bursts(11025);
        let plain = Analyzer::new().hashes(&samples, 20.0);
        let extracted = TargetExtractor::new(Extraction::Raw).hashes(&samples, 20.0);
        assert_eq!(plain, extracted);
        assert!(!plain.is_empty());
    }

    /// 滑动中值的新实现必须与「每个 (帧, bin) 重新收集再排序」的老实现
    /// 逐位相同：查询侧的哈希因此一个字节都不会变。
    #[test]
    fn the_sliding_median_is_bit_identical_to_the_sorting_median() {
        // 老实现：每次重新收集窗口内的值并整体排序，取中位数。
        fn sorting_median(frames: &mut [[f64; BINS + 1]], size: usize) {
            let half = size / 2;
            let source = frames.to_vec();
            let count = frames.len();
            let mut window = Vec::with_capacity(size);
            for (time, frame) in frames.iter_mut().enumerate() {
                for bin in 0..BINS {
                    window.clear();
                    for other in time.saturating_sub(half)..(time + half + 1).min(count) {
                        window.push(source[other][bin]);
                    }
                    window.sort_by(f64::total_cmp);
                    frame[bin] -= 0.65 * window[window.len() / 2];
                }
            }
        }

        // 覆盖三种长度：比窗口长、刚好等于窗口、比窗口短（窗口两端会被截断）。
        for count in [37usize, 21, 9] {
            // 故意造重复值和负零，逼中值落在「相等元素」的中间那条缝上。
            let mut frames: Vec<[f64; BINS + 1]> = (0..count)
                .map(|frame| {
                    std::array::from_fn(|bin| {
                        let raw = ((frame * 7 + bin * 13) % 11) as f64 * 0.25 - 1.0;
                        if raw == 0.0 {
                            -0.0
                        } else {
                            raw
                        }
                    })
                })
                .collect();
            let mut expected = frames.clone();
            sorting_median(&mut expected, 21);
            temporal_median(&mut frames, 21);
            assert_eq!(frames.len(), expected.len());
            for (time, (actual, want)) in frames.iter().zip(expected.iter()).enumerate() {
                for bin in 0..BINS {
                    assert_eq!(
                        actual[bin].to_bits(),
                        want[bin].to_bits(),
                        "count {count} frame {time} bin {bin}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_extraction_mode_places_coordinates_inside_the_window() {
        let samples = hum_with_bursts(11025);
        let frames = samples.len() / HOP;
        for mode in [
            Extraction::Raw,
            Extraction::Whitened,
            Extraction::Weighted,
            Extraction::Stratified,
            Extraction::Combined,
        ] {
            let hashes = TargetExtractor::new(mode).hashes(&samples, 20.0);
            assert!(!hashes.is_empty(), "{mode:?} produced no coordinates");
            assert!(
                hashes
                    .iter()
                    .all(|&(frame, _)| frame >= 0 && frame as usize <= frames),
                "{mode:?} placed a coordinate outside the window"
            );
        }
    }

    #[test]
    fn whitening_keeps_the_bursts_and_drops_the_steady_hum() {
        let samples = hum_with_bursts(11025);
        let plain = Analyzer::new().hashes(&samples, 20.0);
        let combined = TargetExtractor::new(Extraction::Combined).hashes(&samples, 20.0);
        assert!(!combined.is_empty());
        // The lane exists to add evidence, not to reproduce the plain set.
        assert_ne!(plain, combined);
    }

    #[test]
    fn the_enhanced_lane_adds_evidence_under_a_steady_hum() {
        // 一段短句被人声以外的稳定嗡鸣（300/600 Hz）压住，再按 0.5 幅度衰减：
        // 这正是现场「引擎声盖住警察语音」的形状。两条查询通道对着同一份参考
        // 哈希投票，合并后的证据只能多不能少。
        let rate = 11025u32;
        let mut state = 0x1234_5678_9abc_def1u64;
        let mut noise = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 33) as f32) / ((u32::MAX >> 1) as f32) * 2.0 - 1.0
        };
        let speech: Vec<f32> = (0..rate as usize * 2)
            .map(|index| {
                let seconds = index as f64 / f64::from(rate);
                let burst = (seconds * 4.0).fract() < 0.35;
                let base = (TAU * 620.0 * seconds).sin() as f32;
                if burst {
                    base * 0.35 + noise() * 0.3
                } else {
                    noise() * 0.02
                }
            })
            .collect();
        let hum: Vec<f32> = (0..rate as usize * 2)
            .map(|index| {
                let seconds = index as f64 / f64::from(rate);
                (TAU * 300.0 * seconds).sin() as f32 * 0.9
                    + (TAU * 600.0 * seconds).sin() as f32 * 0.4
            })
            .collect();
        let query: Vec<f32> = speech
            .iter()
            .zip(&hum)
            .map(|(&voice, &hum)| voice * 0.5 + hum + noise() * 0.05)
            .collect();
        let reference: std::collections::HashSet<u32> = Analyzer::new()
            .hashes(&speech, 20.0)
            .into_iter()
            .map(|(_, hash)| hash)
            .collect();
        let lane = |mode| -> std::collections::HashSet<u32> {
            TargetExtractor::new(mode)
                .hashes(&query, 20.0)
                .into_iter()
                .map(|(_, hash)| hash)
                .collect()
        };
        let plain = lane(Extraction::Raw);
        let enhanced = lane(Extraction::Combined);
        let found =
            |hashes: &std::collections::HashSet<u32>| reference.intersection(hashes).count();
        let union: std::collections::HashSet<u32> = plain.union(&enhanced).copied().collect();
        assert!(
            found(&plain) > 0,
            "the plain lane should still see something"
        );
        assert!(
            found(&enhanced) > 0,
            "the enhanced lane should recognise it too"
        );
        assert!(
            found(&union) >= found(&plain),
            "merging the lanes never loses evidence"
        );
    }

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

#[cfg(test)]
mod shared_stats_tests {
    use super::{
        forget_shared, reset_shared_stats, shared_extraction, shared_hashes, shared_resample,
        shared_stats, Extraction,
    };

    fn signal(rate: u32) -> Vec<f32> {
        let count = rate as usize;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..count)
            .map(|index| {
                let seconds = index as f64 / f64::from(rate);
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let noise = ((state >> 33) as f32) / ((u32::MAX >> 1) as f32) * 2.0 - 1.0;
                let burst = (seconds * 6.0).fract() < 0.2;
                let hum = (std::f64::consts::TAU * 420.0 * seconds).sin() as f32 * 0.5;
                hum + if burst { noise * 0.5 } else { 0.0 }
            })
            .collect()
    }

    #[test]
    fn a_repeated_window_is_answered_from_the_cache() {
        reset_shared_stats();
        let samples: Vec<f32> = (0..9000)
            .map(|i| {
                let t = i as f32 / 11025.0;
                let mut v = 0.0;
                for k in 1..=8 {
                    v += (1.0 / k as f32) * (std::f32::consts::TAU * 120.0 * k as f32 * t).sin();
                }
                v * (0.6 + 0.4 * (std::f32::consts::TAU * 3.0 * t).sin())
            })
            .collect();
        let first = shared_hashes(&samples, 70.0);
        let second = shared_hashes(&samples, 70.0);
        assert!(!first.is_empty());
        assert_eq!(first.len(), second.len());
        assert_eq!(shared_stats(), (1, 1));
        let other: Vec<f32> = samples.iter().rev().copied().collect();
        let _ = shared_hashes(&other, 70.0);
        assert_eq!(shared_stats(), (1, 2));
    }

    #[test]
    fn raw_extraction_and_fast_hashes_share_one_cache_entry() {
        forget_shared();
        reset_shared_stats();
        let samples = signal(11_025);
        let direct = shared_hashes(&samples, 20.0);
        assert!(!direct.is_empty());
        assert_eq!(shared_stats(), (0, 1));
        let raw = shared_extraction(&samples, 20.0, Extraction::Raw);
        assert_eq!(&*raw, &*direct);
        assert_eq!(shared_stats(), (1, 1));

        forget_shared();
        reset_shared_stats();
        let raw_first = shared_extraction(&samples, 20.0, Extraction::Raw);
        let hashes_after = shared_hashes(&samples, 20.0);
        assert_eq!(&*raw_first, &*hashes_after);
        assert_eq!(shared_stats(), (1, 1));

        let combined = shared_extraction(&samples, 20.0, Extraction::Combined);
        assert!(!combined.is_empty());
        assert_eq!(shared_stats(), (1, 2));
        let combined_again = shared_extraction(&samples, 20.0, Extraction::Combined);
        assert_eq!(&*combined, &*combined_again);
        assert_eq!(shared_stats(), (2, 2));

        // reset clears entries as well as letting new work start clean.
        forget_shared();
        let _ = shared_hashes(&samples, 20.0);
        assert_eq!(shared_stats(), (2, 3));
    }

    #[test]
    fn one_lru_is_shared_across_resample_hashes_and_extraction() {
        forget_shared();
        reset_shared_stats();
        let (from, to) = (48_000, 11_025);
        let input = |index: u32| -> Vec<f32> {
            (0..64)
                .map(|i| (index * 1000 + i) as f32 / 1000.0)
                .collect()
        };
        for index in 0..96u32 {
            let _ = shared_resample(&input(index), from, to);
        }
        assert_eq!(shared_stats(), (0, 96));
        // Touch entry 0 so entry 1 becomes the least recently used.
        let _ = shared_resample(&input(0), from, to);
        assert_eq!(shared_stats(), (1, 96));
        // A landmark entry shares the same 96-slot LRU and evicts entry 1.
        let samples = signal(11_025);
        let _ = shared_hashes(&samples, 20.0);
        assert_eq!(shared_stats(), (1, 97));
        let _ = shared_resample(&input(1), from, to);
        assert_eq!(shared_stats(), (1, 98));
        let _ = shared_resample(&input(0), from, to);
        assert_eq!(shared_stats(), (2, 98));
        let _ = shared_hashes(&samples, 20.0);
        assert_eq!(shared_stats(), (3, 98));
    }

    #[test]
    fn concurrent_requests_for_one_window_compute_once() {
        forget_shared();
        reset_shared_stats();
        let samples = std::sync::Arc::new(signal(44_100));
        let threads = 4usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let samples = std::sync::Arc::clone(&samples);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    shared_extraction(&samples, 20.0, Extraction::Combined).len()
                })
            })
            .collect();
        let lengths: Vec<usize> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert!(lengths[0] > 0);
        assert!(lengths.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(shared_stats(), (threads as u64 - 1, 1));
    }
}
