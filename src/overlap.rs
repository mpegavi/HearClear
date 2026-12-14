//! Continue a known recording when another sound masks its landmarks.
//!
//! The check compares this track's stored peak pairs with the live spectrum,
//! including copies shifted on purpose so a steady vowel cannot pass.

use crate::fingerprint::{Analyzer, HOP};

const SHIFTS: [i32; 45] = {
    let mut shifts = [0; 45];
    let mut index = 0;
    while index < 45 {
        shifts[index] = index as i32 - 22;
        index += 1;
    }
    shifts
};
const MID: usize = 22;

/// `(reference origin frame, distinct matched hashes, last query frame)`.
pub fn verify_rows(
    analyzer: &Analyzer,
    rows: &[(i32, u32)],
    samples: &[f32],
    center: i32,
) -> Option<(i32, usize, i32)> {
    verify_rows_matched(analyzer, rows, samples, center)
        .map(|verified| (verified.origin, verified.hashes, verified.end))
}

/// How the rows lined up, together with the matched peak pairs in query frames.
///
/// The media stereo gate measures left/right balance at the peaks that actually
/// matched a known track, not across the whole mix. The fast continuation path
/// does not run an inverted-index query, so these pairs are the only evidence
/// it can hand the gate without a second library search.
pub struct VerifiedRows {
    /// Reference frame that the first query frame maps to.
    pub origin: i32,
    /// Distinct reference hashes that matched.
    pub hashes: usize,
    /// Query frame of the last confirmed peak.
    pub end: i32,
    /// `(hash, query frame)` for every accepted row.
    pub pairs: Vec<(u32, i32)>,
}

pub fn verify_rows_matched(
    analyzer: &Analyzer,
    rows: &[(i32, u32)],
    samples: &[f32],
    center: i32,
) -> Option<VerifiedRows> {
    if samples.len() < 512 || samples.iter().all(|sample| *sample == 0.0) {
        return None;
    }
    let frames = 1 + samples.len() / HOP;
    let last_frame = center + frames as i32 - 3;
    let rows: Vec<(i32, u32)> = rows
        .iter()
        .copied()
        .filter(|(time, _)| *time >= center + 1 && *time <= last_frame)
        .collect();
    if rows.len() < 9 {
        return None;
    }
    let mut kept = Vec::new();
    for (time, hash) in rows {
        let start = time - center;
        let end = start + (hash & 63) as i32;
        let first = (hash >> 12) as i32;
        let delta = ((hash >> 6) & 63) as i32;
        let second = first + ((delta + 32) % 64 - 32);
        if (frames as i32 - 40..frames as i32 - 1).contains(&end)
            && first >= 4
            && (4..256).contains(&second)
        {
            kept.push((start, end, first, second, hash, end > frames as i32 - 21));
        }
    }
    if kept.len() < 9 || kept.iter().filter(|row| row.5).count() < 4 {
        return None;
    }
    let spec = spectrogram(analyzer, samples);
    let peaks = peak_mask(&spec);
    let mut votes = [0i32; 45];
    let mut fresh = [0i32; 45];
    let mut hit = vec![[false; 45]; kept.len()];
    for (row_index, &(start, end, first, second, _, recent)) in kept.iter().enumerate() {
        for (shift_index, shift) in SHIFTS.iter().enumerate() {
            let near = (20..=24).contains(&shift_index);
            let start_at = start + shift;
            let end_at = end + shift;
            if near && (start_at < 0 || end_at >= frames as i32 - 1) {
                continue;
            }
            let start_frame = start_at.rem_euclid(frames as i32) as usize;
            let end_frame = end_at.rem_euclid(frames as i32) as usize;
            if peaks[start_frame][first as usize] && peaks[end_frame][second as usize] {
                hit[row_index][shift_index] = true;
                votes[shift_index] += 1;
                if recent {
                    fresh[shift_index] += 1;
                }
            }
        }
    }
    let best = (20..25)
        .max_by(|&left, &right| {
            let score = |index| votes[index] as f64 + 0.4 * fresh[index] as f64;
            score(left).total_cmp(&score(right))
        })
        .unwrap_or(MID);
    let far = |index: usize| SHIFTS[index].abs() > 5;
    for (counts, floor, margin) in [(votes, 4.0, 6), (fresh, 2.0, 3)] {
        let background: Vec<f64> = counts
            .iter()
            .enumerate()
            .filter(|(index, _)| far(*index))
            .map(|(_, count)| f64::from(*count))
            .collect();
        if background.is_empty() {
            return None;
        }
        let max = background.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mean = background.iter().sum::<f64>() / background.len() as f64;
        let variance = background
            .iter()
            .map(|value| (value - mean).powi(2))
            .sum::<f64>()
            / background.len() as f64;
        if f64::from(counts[best]) < max + f64::from(margin)
            || f64::from(counts[best]) - mean < floor * (2.0 + variance.sqrt())
        {
            return None;
        }
    }
    let shift = SHIFTS[best];
    let mut accepted_bins = std::collections::HashSet::new();
    let mut accepted_hashes = std::collections::HashSet::new();
    let mut ends = std::collections::BTreeSet::new();
    let mut pairs = Vec::new();
    for (row, &(start, end, first, _, hash, recent)) in hit.iter().zip(&kept) {
        if !row[best] {
            continue;
        }
        accepted_bins.insert(first);
        accepted_hashes.insert(hash);
        // Query frame of this reference row: `start + shift`.
        pairs.push((hash, start + shift));
        if recent {
            ends.insert(end);
        }
    }
    if ends.len() < 3 || accepted_bins.len() < 5 {
        return None;
    }
    Some(VerifiedRows {
        origin: center - shift,
        hashes: accepted_hashes.len(),
        end: *ends.iter().next_back().unwrap() + shift,
        pairs,
    })
}

fn spectrogram(analyzer: &Analyzer, samples: &[f32]) -> Vec<[f64; 256]> {
    let frames = 1 + samples.len() / HOP;
    let mut spec = Vec::with_capacity(frames);
    for frame in 0..frames {
        spec.push(analyzer.magnitude_frame(samples, frame * HOP));
    }
    let mut peak = 0.0f64;
    for frame in &spec {
        for value in frame {
            peak = peak.max(*value);
        }
    }
    let floor = (peak * 1e-6).max(1e-10);
    for frame in &mut spec {
        for value in frame {
            *value = (*value).max(floor).ln();
        }
    }
    spec
}

fn peak_mask(spec: &[[f64; 256]]) -> Vec<[bool; 256]> {
    let frames = spec.len();
    let mut contrast = vec![[0.0; 256]; frames];
    for (frame, row) in spec.iter().enumerate() {
        for bin in 0..256 {
            contrast[frame][bin] = row[bin] - mean_reflect(row, bin as isize, 13);
        }
    }
    for bin in 0..256 {
        let column: Vec<f64> = contrast.iter().map(|row| row[bin]).collect();
        for frame in 0..frames {
            contrast[frame][bin] -= 0.75 * mean_reflect(&column, frame as isize, 21);
        }
    }
    let mut peaks = vec![[false; 256]; frames];
    for frame in 0..frames {
        for bin in 0..256 {
            let neighborhood = max_reflect(&spec[frame], bin as isize, 5);
            peaks[frame][bin] = spec[frame][bin] >= neighborhood && contrast[frame][bin] > 0.40;
        }
    }
    let narrow = peaks.clone();
    for frame in 0..frames {
        for bin in 0..256 {
            peaks[frame][bin] = (-1..=1).any(|offset| {
                let at = reflect_index(frame as isize + offset, frames);
                narrow[at][bin]
            });
        }
    }
    peaks
}

fn reflect_index(mut index: isize, length: usize) -> usize {
    let length = length as isize;
    if length <= 1 {
        return 0;
    }
    let period = length * 2;
    index %= period;
    if index < 0 {
        index += period;
    }
    if index >= length {
        index = period - index - 1;
    }
    index as usize
}

fn mean_reflect(values: &[f64], center: isize, size: usize) -> f64 {
    let radius = size as isize / 2;
    let mut sum = 0.0;
    for offset in -radius..=radius {
        sum += values[reflect_index(center + offset, values.len())];
    }
    sum / size as f64
}

fn max_reflect(values: &[f64], center: isize, size: usize) -> f64 {
    let radius = size as isize / 2;
    (-radius..=radius)
        .map(|offset| values[reflect_index(center + offset, values.len())])
        .fold(f64::NEG_INFINITY, f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bursts(seed: u64) -> Vec<f32> {
        let rate = 11025usize;
        let mut sound = vec![0.0f32; 8 * rate];
        let mut state = seed | 1;
        let mut unit = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 40) as f64 / f64::from(1u32 << 24)
        };
        for _ in 0..160 {
            let room = sound.len() - rate;
            let start = (unit() * room as f64) as usize;
            let len = ((0.055 + unit() * 0.16) * rate as f64) as usize;
            let freq = 120.0 + unit() * 2200.0;
            let bend = (unit() - 0.5) * 900.0;
            for index in 0..len.min(sound.len() - start) {
                let time = index as f64 / rate as f64;
                let window =
                    0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / len.max(1) as f64).cos();
                sound[start + index] += (window
                    * (std::f64::consts::TAU * (freq * time + bend * time * time)).sin())
                    as f32;
            }
        }
        sound
    }

    #[test]
    fn masked_track_matches_its_time_and_rejects_the_wrong_one() {
        let reference = bursts(351);
        let voice = bursts(44);
        let analyzer = Analyzer::new();
        let rows = analyzer.hashes(&reference, 70.0);
        let rate = 11025usize;
        let start = (1.15 * rate as f64) as usize;
        let stop = start + (2.35 * rate as f64) as usize;
        let foreground = &voice[start..stop];
        let mixed: Vec<f32> = reference[start..stop]
            .iter()
            .zip(foreground)
            .map(|(known, other)| known + 3.0 * other)
            .collect();
        let center = (start / HOP) as i32;
        let matched =
            verify_rows_matched(&analyzer, &rows, &mixed, center).expect("masked reference");
        assert!(
            (matched.origin - center).abs() <= 1,
            "origin {} center {center}",
            matched.origin
        );
        // 对上的行要带着查询帧一起交回：媒体门控靠这批峰测左右差。
        assert!(!matched.pairs.is_empty());
        let frames = 1 + mixed.len() as i32 / HOP as i32;
        assert!(
            matched
                .pairs
                .iter()
                .all(|&(_, frame)| frame >= 0 && frame < frames),
            "峰对里的查询帧越界了"
        );
        let tuple = verify_rows(&analyzer, &rows, &mixed, center).expect("wrapper");
        assert_eq!(
            tuple,
            (matched.origin, matched.hashes, matched.end),
            "旧接口与新接口的结果要一致"
        );
        assert!(verify_rows(&analyzer, &rows, foreground, center).is_none());
        assert!(verify_rows(&analyzer, &rows, &mixed, center + 60).is_none());
    }
}
