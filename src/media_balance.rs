//! 电台、播客和歌词的左右声道差。
//!
//! 只在已经对上的指纹峰附近比左右能量，不看整段混音。绝对差大于 8 dB 要连续两个窗口都测到
//! 才藏起字幕和歌词，锁定和播放进度还留着。恢复要靠最近 3 秒里多次重新测到不超过 8 dB，
//! 而且这些测量跨度至少 1.5 秒。缺一次测量不会把已经藏住的放出来，也不会把还没藏的藏起来，
//! 并会清零还没凑满的连续失衡计数。

use crate::fingerprint::{Analyzer, HOP};
use std::collections::{HashMap, HashSet};

pub const LIMIT_DB: f64 = 8.0;
pub const RECOVERY_SECONDS: f64 = 1.5;
pub const RECOVERY_WINDOW_SECONDS: f64 = 3.0;
/// 连续多少个窗口测到失衡才隐藏。单个窗口的偶然偏移（内容本身很宽、混音里某一路
/// 临时占优）不让字幕闪一下；正常切音源时多等一个窗口而已。
pub const HIDE_CONFIRMATIONS: usize = 2;

/// 恰好 8 dB 仍算平衡。浮点增益可能比整数阈值高出不到百万分之一分贝。
pub fn imbalance(difference: f64) -> bool {
    difference.is_finite() && difference.abs() > LIMIT_DB + 1e-6
}

#[derive(Clone, Debug, Default)]
pub struct MediaStereoGate {
    track: Option<i64>,
    origin: Option<f64>,
    last_capture: Option<f64>,
    balanced: Vec<f64>,
    /// 还没藏住时连续测到失衡的次数。
    imbalanced: usize,
    blocked: bool,
}

impl MediaStereoGate {
    pub fn blocked(&self) -> bool {
        self.blocked
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 这一窗若没有新的锁定观测，`track` 留空。测不出峰时 `difference` 也留空。
    ///
    /// 换了一条录音，或者同一条录音的起点跳过 `jump` 秒，旧的隐藏状态作废，再按这一窗重判。
    pub fn update(
        &mut self,
        track: Option<i64>,
        origin: Option<f64>,
        end: f64,
        difference: Option<f64>,
        interval: f64,
        jump: f64,
    ) -> bool {
        let window = RECOVERY_WINDOW_SECONDS.max(RECOVERY_SECONDS + 2.0 * interval);
        self.balanced
            .retain(|time| (0.0..=window + 1e-6).contains(&(end - time)));
        let (Some(track), Some(origin)) = (track, origin) else {
            return self.blocked;
        };
        // 同一窗被重复读取，或者时间没往前走，不能当成新的观测。
        if self.last_capture.is_some_and(|last| end <= last) {
            return self.blocked;
        }
        if self.track != Some(track) || self.origin.is_none_or(|old| (origin - old).abs() >= jump) {
            self.reset();
            self.track = Some(track);
            self.origin = Some(origin);
        }
        self.last_capture = Some(end);
        match difference {
            Some(difference) if imbalance(difference) => {
                self.balanced.clear();
                if !self.blocked {
                    self.imbalanced += 1;
                    if self.imbalanced >= HIDE_CONFIRMATIONS {
                        self.blocked = true;
                        self.imbalanced = 0;
                    }
                }
            }
            Some(difference) if difference.is_finite() && self.blocked => {
                self.imbalanced = 0;
                self.balanced.push(end);
                // 缺测不计入次数，光等时间也不算。次数和跨度都要够。
                let support = (self.balanced.len().saturating_sub(1)) as f64 * interval;
                if support >= RECOVERY_SECONDS - 1e-6
                    && end - self.balanced[0] >= RECOVERY_SECONDS - 1e-6
                {
                    self.blocked = false;
                    self.balanced.clear();
                }
            }
            _ => {
                // 平衡或测不出来的窗口都会打断「连续失衡」，下次要重新凑满。
                self.imbalanced = 0;
            }
        }
        self.blocked
    }
}

/// 在对上的峰上估计左右能量差的绝对值。峰不够、声道不够时返回空，调用方不能据此隐藏。
///
/// `pairs` 是 `(哈希, 查询帧)`，帧号对着这段已经重采样到指纹率的左右声道。
pub fn matched_stereo_difference(
    analyzer: &Analyzer,
    left: &[f32],
    right: &[f32],
    rate: u32,
    pairs: &[(u32, i32)],
) -> Option<f64> {
    if left.len() != right.len() || left.len() < 512 || pairs.is_empty() {
        return None;
    }
    let frames = left.len() / HOP + 1;
    let recent = (0.5 * f64::from(rate) / HOP as f64).round() as i32;
    let first = 1.max(frames as i32 - 1 - recent);
    let mut points = HashSet::<(i32, i32)>::new();
    for &(hash, frame) in pairs {
        let low = (hash >> 12) as i32;
        let signed = (((hash >> 6) + 32) % 64) as i32 - 32;
        let high = low + signed;
        let distance = (hash & 63) as i32;
        for (time, frequency) in [(frame, low), (frame + distance, high)] {
            if first <= time && time < frames as i32 - 1 && (4..255).contains(&frequency) {
                points.insert((time, frequency));
            }
        }
    }
    let times: HashSet<_> = points.iter().map(|(time, _)| *time).collect();
    let frequencies: HashSet<_> = points.iter().map(|(_, frequency)| *frequency).collect();
    if points.len() < 4 || times.len() < 2 || frequencies.len() < 2 {
        return None;
    }
    let mut left_cache: HashMap<usize, [f64; 256]> = HashMap::new();
    let mut right_cache: HashMap<usize, [f64; 256]> = HashMap::new();
    let mut ratios = Vec::with_capacity(points.len());
    for (time, frequency) in points {
        let time = time as usize;
        let frequency = frequency as usize;
        let mut left_power = 0.0;
        let mut right_power = 0.0;
        for frame in time - 1..=time + 1 {
            for bin in frequency - 1..=frequency + 1 {
                left_power += power_bin(analyzer, left, &mut left_cache, frame, bin);
                right_power += power_bin(analyzer, right, &mut right_cache, frame, bin);
            }
        }
        if left_power.is_finite() && right_power.is_finite() && left_power.max(right_power) > 1e-20
        {
            ratios.push(10.0 * (left_power.max(1e-20) / right_power.max(1e-20)).log10());
        }
    }
    if ratios.len() < 4 {
        return None;
    }
    ratios.sort_by(|left, right| left.total_cmp(right));
    let mid = ratios.len() / 2;
    let median = if ratios.len() % 2 == 1 {
        ratios[mid]
    } else {
        (ratios[mid - 1] + ratios[mid]) / 2.0
    };
    median.abs().is_finite().then_some(median.abs())
}

fn power_bin(
    analyzer: &Analyzer,
    samples: &[f32],
    cache: &mut HashMap<usize, [f64; 256]>,
    frame: usize,
    bin: usize,
) -> f64 {
    let spectrum = cache.entry(frame).or_insert_with(|| {
        analyzer
            .magnitude_frame(samples, frame * HOP)
            .map(|magnitude| magnitude * magnitude)
    });
    spectrum[bin]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_decibels_stays_visible_and_anything_past_it_hides() {
        let mut gate = MediaStereoGate::default();
        assert!(!gate.update(Some(1), Some(0.0), 1.0, Some(8.0), 0.5, 0.65));
        // 单个窗口失衡先不藏；连续两个窗口都测到才藏。
        assert!(!gate.update(Some(1), Some(0.0), 1.5, Some(8.01), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 2.0, Some(8.01), 0.5, 0.65));
        // 测不出峰，不能把已经藏住的放出来。
        assert!(gate.update(Some(1), Some(0.0), 2.5, None, 0.5, 0.65));
    }

    #[test]
    fn a_single_imbalanced_window_does_not_hide_and_a_balanced_one_resets_it() {
        let mut gate = MediaStereoGate::default();
        assert!(!gate.update(Some(1), Some(0.0), 1.0, Some(12.0), 0.5, 0.65));
        // 中间夹一个平衡窗口，前面的失衡不能接着算。
        assert!(!gate.update(Some(1), Some(0.0), 1.5, Some(1.0), 0.5, 0.65));
        assert!(!gate.update(Some(1), Some(0.0), 2.0, Some(12.0), 0.5, 0.65));
        assert!(!gate.update(Some(1), Some(0.0), 2.5, None, 0.5, 0.65));
        assert!(!gate.update(Some(1), Some(0.0), 3.0, Some(12.0), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 3.5, Some(12.0), 0.5, 0.65));
    }

    #[test]
    fn recovery_needs_repeated_balance_across_one_and_a_half_seconds() {
        let mut gate = MediaStereoGate::default();
        assert!(!gate.update(Some(7), Some(3.0), 10.0, Some(10.0), 0.5, 0.65));
        assert!(gate.update(Some(7), Some(3.0), 10.5, Some(10.0), 0.5, 0.65));
        for end in [11.0, 11.5, 12.0] {
            assert!(gate.update(Some(7), Some(3.0), end, Some(1.0), 0.5, 0.65));
        }
        // 四次平衡：间隔 0.5 秒，跨度 1.5 秒，这时才重新显示。
        assert!(!gate.update(Some(7), Some(3.0), 12.5, Some(1.0), 0.5, 0.65));
    }

    #[test]
    fn a_new_imbalance_or_a_new_recording_drops_the_recovery() {
        let mut gate = MediaStereoGate::default();
        assert!(!gate.update(Some(1), Some(0.0), 1.0, Some(10.0), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 1.5, Some(10.0), 0.5, 0.65));
        // 一次平衡开始累计恢复，再来一次失衡就把恢复作废、继续隐藏。
        assert!(gate.update(Some(1), Some(0.0), 2.0, Some(1.0), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 2.5, Some(12.0), 0.5, 0.65));
        // 换录音先解除隐藏；新录音这一窗偏侧只算待确认，下一窗还偏才再藏。
        assert!(!gate.update(Some(2), Some(0.0), 3.0, Some(1.0), 0.5, 0.65));
        assert!(!gate.update(Some(2), Some(0.0), 3.5, Some(10.0), 0.5, 0.65));
        assert!(gate.update(Some(2), Some(0.0), 4.0, Some(10.0), 0.5, 0.65));
    }

    #[test]
    fn a_timestamp_that_does_not_advance_is_not_a_new_observation() {
        let mut gate = MediaStereoGate::default();
        assert!(!gate.update(Some(1), Some(0.0), 2.0, Some(10.0), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 2.5, Some(10.0), 0.5, 0.65));
        // 时间回退或原地不动：既不解锁，也不把平衡样本记进去。
        assert!(gate.update(Some(1), Some(0.0), 1.5, Some(1.0), 0.5, 0.65));
        assert!(gate.update(Some(1), Some(0.0), 2.5, Some(1.0), 0.5, 0.65));
        // 真正往前走了才开始累计：3.0、3.5、4.0、4.5 四次平衡，跨度 1.5 秒才放出来。
        for end in [3.0, 3.5, 4.0] {
            assert!(gate.update(Some(1), Some(0.0), end, Some(1.0), 0.5, 0.65));
        }
        assert!(!gate.update(Some(1), Some(0.0), 4.5, Some(1.0), 0.5, 0.65));
    }

    #[test]
    fn matched_peaks_report_the_channel_gain() {
        let rate = 11_025;
        let mut noise = 1u32;
        let mut sample = || {
            noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
            (noise >> 8) as f32 / 16_777_216.0 - 1.0
        };
        let count = rate;
        let gain = 10f32.powf(10.0 / 20.0);
        let left: Vec<f32> = (0..count).map(|_| sample()).collect();
        let right: Vec<f32> = left.iter().map(|value| value / gain).collect();
        // 两个哈希给出四个不同的时频点，都落在最近 0.5 秒里，并且避开两端。
        let pairs = [
            ((40u32) << 12) | (10 << 6) | 6,
            ((60u32) << 12) | (8 << 6) | 5,
        ];
        // 最近 0.5 秒大约从第 21 帧开始，峰要落在这段里。
        let frames = [24i32, 26];
        let pairs = [(pairs[0], frames[0]), (pairs[1], frames[1])];
        let difference =
            matched_stereo_difference(&Analyzer::new(), &left, &right, rate, &pairs).unwrap();
        assert!((difference - 10.0).abs() < 0.05, "{difference}");
        assert!(matched_stereo_difference(&Analyzer::new(), &left, &[], rate, &pairs).is_none());
    }
}
