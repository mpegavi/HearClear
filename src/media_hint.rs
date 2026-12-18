//! Port of upstream `npc_startup.py` media masking helpers.
//!
//! When a media channel (radio/music) is locked on a known programme, it
//! publishes a bounded set of reference rows around the current playback
//! position as a `MediaHint`. The NPC startup probe uses that hint to attenuate
//! only the aligned time-frequency peaks of the known programme in its own
//! window, so dialogue mixed over music can surface in the full-library scan.
//! The reduced PCM is only used to propose a candidate; owner-side acceptance
//! still re-checks the original PCM.
use crate::library::Library;

const FFT: usize = 512;
const HOP: usize = 256;
const BINS: usize = FFT / 2 + 1;

/// Immutable per-window reference rows from a locked media recording.
#[derive(Clone, Debug)]
pub struct MediaHint {
    /// Media match capture timestamp (`match.capture_timestamp` upstream).
    pub(crate) capture_timestamp: f64,
    /// Media playback position at that timestamp, in seconds.
    pub(crate) position: f64,
    /// Sample rate the hint rows were computed for.
    pub(crate) rate: u32,
    /// `(frame, hash)` reference rows around the playback position.
    pub(crate) rows: std::sync::Arc<[(i32, u32)]>,
}

impl MediaHint {
    /// Bound the immutable media landmarks to the current dialogue window
    /// (upstream `npc_startup.media_hint`).
    pub(crate) fn build(
        library: &mut Library,
        capture_timestamp: f64,
        position: f64,
        track: i64,
    ) -> Option<Self> {
        let rate = library.config.rate;
        let rate_f = f64::from(rate);
        let hop = HOP as f64;
        let center = (position * rate_f / hop).round() as i64;
        let first = center - (2.35 * rate_f / hop).round() as i64 - 64;
        let last = center + (0.75 * rate_f / hop).round() as i64 + 1;
        let rows = library.reference_rows(track, first, last).ok().flatten()?;
        if rows.is_empty() {
            return None;
        }
        Some(Self {
            capture_timestamp,
            position,
            rate,
            rows: rows.into(),
        })
    }
}

#[derive(Clone, Copy, Default)]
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

    fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }
}

fn fft(values: &mut [Complex], inverse: bool) {
    let length = values.len();
    debug_assert!(length.is_power_of_two());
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
        let angle = (if inverse { 2.0 } else { -2.0 }) * std::f64::consts::PI / size as f64;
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

fn hann() -> [f64; FFT] {
    std::array::from_fn(|index| {
        0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / FFT as f64).cos()
    })
}

/// Forward STFT matching `scipy.signal.stft(..., nperseg=512, noverlap=256)`:
/// periodic Hann window, centred zero boundary, `1 + ceil(len / HOP)` frames.
fn stft(pcm: &[f32]) -> Vec<[Complex; BINS]> {
    let window = hann();
    let frames = 1 + pcm.len().div_ceil(HOP);
    let mut output = Vec::with_capacity(frames);
    for frame in 0..frames {
        let mut values = [Complex::ZERO; FFT];
        for (index, slot) in values.iter_mut().enumerate() {
            let position = (frame * HOP + index) as isize - (HOP as isize);
            if position >= 0 && (position as usize) < pcm.len() {
                *slot = Complex {
                    re: f64::from(pcm[position as usize]) * window[index],
                    im: 0.0,
                };
            }
        }
        fft(&mut values, false);
        let mut bins = [Complex::ZERO; BINS];
        bins.copy_from_slice(&values[..BINS]);
        output.push(bins);
    }
    output
}

/// Inverse STFT matching the forward framing above (Hann analysis and
/// synthesis windows, weighted overlap-add normalisation).
fn istft(spectrum: &[[Complex; BINS]], len: usize) -> Vec<f32> {
    let window = hann();
    let frames = spectrum.len();
    let padded = frames * HOP + HOP;
    let mut output = vec![0.0f64; padded];
    let mut norm = vec![0.0f64; padded];
    for (frame, bins) in spectrum.iter().enumerate() {
        let mut values = [Complex::ZERO; FFT];
        values[0] = Complex {
            re: bins[0].re,
            im: 0.0,
        };
        values[BINS - 1] = Complex {
            re: bins[BINS - 1].re,
            im: 0.0,
        };
        for bin in 1..BINS - 1 {
            values[bin] = bins[bin];
            values[FFT - bin] = bins[bin].conj();
        }
        fft(&mut values, true);
        for (index, value) in values.iter().enumerate() {
            let position = frame * HOP + index;
            let w = window[index];
            output[position] += value.re * w;
            norm[position] += w * w;
        }
    }
    let start = HOP;
    (0..len)
        .map(|index| {
            let position = start + index;
            if position >= output.len() || norm[position] <= 1e-12 {
                0.0
            } else {
                (output[position] / norm[position]) as f32
            }
        })
        .collect()
}

/// Attenuate only the known programme's aligned time-frequency peaks
/// (upstream `npc_startup.suppress_media`). Returns `None` when the hint does
/// not apply to this window or covers nothing in it.
pub(crate) fn suppress_media(
    pcm: &[f32],
    end: f64,
    rate: u32,
    hint: &MediaHint,
) -> Option<Vec<f32>> {
    let elapsed = end - hint.capture_timestamp;
    if hint.rate != rate
        || !(elapsed > 0.0 && elapsed <= 0.75)
        || hint.rows.is_empty()
        || pcm.len() < FFT
    {
        return None;
    }
    let rate_f = f64::from(rate);
    let start = ((hint.position + elapsed - pcm.len() as f64 / rate_f) * rate_f / HOP as f64)
        .round() as i64;
    let columns = 1 + pcm.len().div_ceil(HOP);
    let mut mask = vec![false; BINS * columns];
    for &(t, hash) in hint.rows.iter() {
        let frame = i64::from(t) - start;
        let frequency = i64::from(hash >> 12);
        let phase = i64::from(hash & 63);
        let band = ((i64::from(hash >> 6) + 32) % 64) - 32;
        for (column, bin) in [(frame, frequency), (frame + phase, frequency + band)] {
            if column >= 0 && column < columns as i64 && bin >= 0 && bin < BINS as i64 {
                mask[bin as usize * columns + column as usize] = true;
            }
        }
    }
    if !mask.iter().any(|&set| set) {
        return None;
    }
    // scipy.ndimage.maximum_filter(mask, size=(3, 3)) with default reflect mode.
    let mut dilated = vec![false; mask.len()];
    for bin in 0..BINS {
        for column in 0..columns {
            if !mask[bin * columns + column] {
                continue;
            }
            for other_bin in bin.saturating_sub(1)..=(bin + 1).min(BINS - 1) {
                for other_column in column.saturating_sub(1)..=(column + 1).min(columns - 1) {
                    dilated[other_bin * columns + other_column] = true;
                }
            }
        }
    }
    let mut spectrum = stft(pcm);
    for (frame, bins) in spectrum.iter_mut().enumerate() {
        for (bin, value) in bins.iter_mut().enumerate() {
            if bin < BINS && frame < columns && dilated[bin * columns + frame] {
                value.re *= 0.14;
                value.im *= 0.14;
            }
        }
    }
    let mut reduced = istft(&spectrum, pcm.len());
    debug_assert_eq!(reduced.len(), pcm.len());
    if reduced.len() != pcm.len() {
        reduced.resize(pcm.len(), 0.0);
    }
    Some(reduced)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(bin: usize, len: usize, rate: u32) -> Vec<f32> {
        (0..len)
            .map(|index| {
                (2.0 * std::f64::consts::PI * bin as f64 * index as f64 * rate as f64
                    / (FFT as f64 * rate as f64))
                    .sin() as f32
            })
            .collect()
    }

    fn power_at(samples: &[f32], rate: u32, bin: usize) -> f64 {
        let frequency =
            2.0 * std::f64::consts::PI * bin as f64 * rate as f64 / (FFT as f64 * rate as f64);
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (index, sample) in samples.iter().enumerate() {
            let angle = frequency * index as f64;
            re += f64::from(*sample) * angle.cos();
            im -= f64::from(*sample) * angle.sin();
        }
        re * re + im * im
    }

    #[test]
    fn suppression_attenuates_only_the_masked_peak() {
        let rate = 11025u32;
        let len = 4096usize;
        let target = tone(40, len, rate);
        let other = tone(100, len, rate);
        let pcm: Vec<f32> = target
            .iter()
            .zip(&other)
            .map(|(a, b)| 0.25 * (a + b))
            .collect();
        let end = 1.0;
        let stamp = end - 0.2;
        let position = len as f64 / f64::from(rate) - 0.2;
        let hint = MediaHint {
            capture_timestamp: stamp,
            position,
            rate,
            rows: std::sync::Arc::from([(10i32, 40u32 << 12)]),
        };
        let reduced = suppress_media(&pcm, end, rate, &hint).expect("hint applies");
        assert_eq!(reduced.len(), pcm.len());
        assert!(reduced.iter().all(|sample| sample.is_finite()));
        // Frame 10 and its neighbours are masked; this 512-sample slice is
        // covered only by masked frames.
        let slice = 2320..2832;
        let target_before = power_at(&pcm[slice.clone()], rate, 40);
        let target_after = power_at(&reduced[slice.clone()], rate, 40);
        let other_before = power_at(&pcm[slice.clone()], rate, 100);
        let other_after = power_at(&reduced[slice], rate, 100);
        assert!(
            target_after < target_before * 0.4,
            "masked peak must lose most of its power: {target_before} -> {target_after}"
        );
        assert!(
            other_after > other_before * 0.9,
            "unrelated peak must be preserved: {other_before} -> {other_after}"
        );
    }

    #[test]
    fn suppression_rejects_inapplicable_hints() {
        let rate = 11025u32;
        let pcm = tone(40, 2048, rate);
        let row = [(10i32, 40u32 << 12)];
        let base = MediaHint {
            capture_timestamp: 1.0,
            position: 0.0,
            rate,
            rows: std::sync::Arc::from(row),
        };
        // Too short.
        assert!(suppress_media(&pcm[..FFT - 1], 1.05, rate, &base).is_none());
        // Wrong sample rate.
        assert!(suppress_media(&pcm, 1.05, 48000, &base).is_none());
        // Not after the capture timestamp / too old.
        assert!(suppress_media(&pcm, 0.95, rate, &base).is_none());
        assert!(suppress_media(&pcm, 1.95, rate, &base).is_none());
        // Empty rows.
        let empty = MediaHint {
            rows: std::sync::Arc::from([]),
            ..base.clone()
        };
        assert!(suppress_media(&pcm, 1.05, rate, &empty).is_none());
        // Rows whose points fall entirely outside the window.
        let outside = MediaHint {
            rows: std::sync::Arc::from([(1_000_000i32, 40u32 << 12)]),
            ..base
        };
        assert!(suppress_media(&pcm, 1.05, rate, &outside).is_none());
    }

    #[test]
    fn unmodified_spectrum_reconstructs_the_input() {
        let len = 2048usize;
        let pcm: Vec<f32> = (0..len)
            .map(|index| ((index as f32 * 0.07).sin() * 0.2) + ((index as f32 * 0.31).cos() * 0.1))
            .collect();
        let spectrum = stft(&pcm);
        let rebuilt = istft(&spectrum, len);
        let error: f32 = pcm
            .iter()
            .zip(&rebuilt)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(error < 1e-4, "reconstruction error too large: {error}");
    }
}
