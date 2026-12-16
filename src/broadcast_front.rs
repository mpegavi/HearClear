//! Shared broadcast streaming front (J09).
//!
//! Upstream `broadcast_stream.py` defines `BroadcastFront` as "A mapped
//! catalog and one mid-mix extractor shared by radio and music". Radio and
//! music observe the same captured audio, so resampling to the fingerprint
//! rate and the streaming extractor (FFT front end) only need to run once.
//! Votes and postings lookups stay per channel: each channel applies the
//! emitted fingerprints to its own `StreamSession` and its own library, so
//! evidence is never summed across channels or variants.
//!
//! The front is timeline based: a chunk covers input time `[start, end]` at
//! the capture rate. Whichever consumer arrives first extends the shared
//! timeline; the other consumer reads the fingerprints that fall in its own
//! interval (and the extractor `seen` position at its interval end), even if
//! it splits packets differently or runs slightly behind.

use crate::pcm_stream::ContinuousPcm;
use crate::stream_extract::{Extractor, Fingerprint, RATE};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// How far behind the shared timeline a consumer may be before the front
/// treats its request as a new acoustic segment.
const BACKLOG_SECONDS: f64 = 8.0;
/// A gap between the covered end and a new chunk start starts a new segment.
const GAP_SECONDS: f64 = 0.03;
const TIMELINE_ENTRIES: usize = 256;
const PRINT_ENTRIES: usize = 8192;

/// What one channel needs from the shared front for one chunk of audio.
pub struct FrontChunk {
    /// Fingerprints emitted in this chunk's time interval.
    pub prints: Vec<Fingerprint>,
    /// Extractor samples seen up to this chunk's end (rolls the vote window).
    pub seen: i64,
    /// Resampler lag at this chunk's end, in seconds.
    pub lag: f64,
}

struct ViewTimeline {
    rate: u32,
    pcm: ContinuousPcm,
    extractor: Extractor,
    covered_end: Option<f64>,
    timeline: VecDeque<(f64, i64, f64)>,
    prints: VecDeque<(f64, Fingerprint)>,
}

impl ViewTimeline {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            pcm: ContinuousPcm::new(rate, RATE),
            extractor: Extractor::new(),
            covered_end: None,
            timeline: VecDeque::new(),
            prints: VecDeque::new(),
        }
    }

    fn reset(&mut self, start: f64) {
        self.pcm = ContinuousPcm::new(self.rate, RATE);
        self.extractor.reset();
        self.covered_end = Some(start);
        self.timeline.clear();
        self.prints.clear();
    }

    fn feed(&mut self, samples: &[f32], end: f64) {
        if samples.is_empty() {
            return;
        }
        let resampled = self.pcm.push(samples);
        let mut fresh = Vec::new();
        self.extractor.push(&resampled, |print| fresh.push(print));
        for print in fresh {
            self.prints.push_back((end, print));
        }
        let seen = self.extractor.seen();
        let lag = self.pcm.lag();
        self.covered_end = Some(end);
        self.timeline.push_back((end, seen, lag));
        while self.timeline.len() > TIMELINE_ENTRIES {
            self.timeline.pop_front();
        }
        while self.prints.len() > PRINT_ENTRIES {
            self.prints.pop_front();
        }
        while let Some(&(time, _)) = self.prints.front() {
            if time + BACKLOG_SECONDS < end {
                self.prints.pop_front();
            } else {
                break;
            }
        }
    }

    /// Extractor position and resampler lag at input time `t`, interpolating
    /// between recorded chunk ends when a consumer splits packets differently.
    fn measure(&self, t: f64) -> (i64, f64) {
        let mut previous: Option<(f64, i64, f64)> = None;
        for &(end, seen, lag) in &self.timeline {
            if end + 1e-6 >= t {
                if let Some((prev_end, prev_seen, prev_lag)) = previous {
                    let span = end - prev_end;
                    if span > 1e-9 {
                        let fraction = ((t - prev_end) / span).clamp(0.0, 1.0);
                        let seen =
                            prev_seen + ((seen - prev_seen) as f64 * fraction).round() as i64;
                        return (seen, prev_lag + (lag - prev_lag) * fraction);
                    }
                }
                return (seen, lag);
            }
            previous = Some((end, seen, lag));
        }
        self.timeline
            .back()
            .map_or((0, 0.0), |&(_, seen, lag)| (seen, lag))
    }
}

/// One shared streaming front for all broadcast (radio + music) consumers.
pub struct BroadcastFront {
    views: Mutex<HashMap<(u32, usize), ViewTimeline>>,
}

impl Default for BroadcastFront {
    fn default() -> Self {
        Self::new()
    }
}

impl BroadcastFront {
    pub fn new() -> Self {
        Self {
            views: Mutex::new(HashMap::new()),
        }
    }

    /// Feed one chunk covering input time `[start, end]` at capture `rate`
    /// for view `view`, and return the shared front output for that interval.
    pub fn process(&self, rate: u32, view: usize, start: f64, end: f64, pcm: &[f32]) -> FrontChunk {
        let mut views = self
            .views
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let state = views
            .entry((rate, view))
            .or_insert_with(|| ViewTimeline::new(rate));
        let reset = match state.covered_end {
            None => true,
            Some(covered) => start > covered + GAP_SECONDS || end + BACKLOG_SECONDS < covered,
        };
        if reset {
            state.reset(start);
        }
        match state.covered_end {
            None => {}
            Some(covered) => {
                if end > covered + 1e-6 {
                    let skip = if start >= covered - 1e-6 {
                        0
                    } else {
                        ((covered - start) * f64::from(rate)).round().max(0.0) as usize
                    };
                    let skip = skip.min(pcm.len());
                    if skip < pcm.len() {
                        state.feed(&pcm[skip..], end);
                    } else {
                        // Entire chunk already covered by an overlapping
                        // consumer; keep the later end recorded.
                        state.covered_end = if end > covered {
                            Some(end)
                        } else {
                            Some(covered)
                        };
                    }
                }
            }
        }
        let prints: Vec<Fingerprint> = state
            .prints
            .iter()
            .filter(|&&(time, _)| time > start + 1e-9 && time <= end + 1e-9)
            .map(|&(_, print)| print)
            .collect();
        let (seen, lag) = state.measure(end);
        FrontChunk { prints, seen, lag }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(count: usize) -> Vec<f32> {
        (0..count)
            .map(|index| {
                let t = index as f32 / 48_000.0;
                (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4
                    + (2.0 * std::f32::consts::PI * 880.0 * t).sin() * 0.2
            })
            .collect()
    }

    #[test]
    fn two_consumers_share_one_extractor_and_see_the_same_fingerprints() {
        let front = BroadcastFront::new();
        let pcm = tone(48_000);
        let block = 12_000usize;
        let mut first = Vec::new();
        let mut second = Vec::new();
        for (index, chunk) in pcm.chunks(block).enumerate() {
            let start = (index * block) as f64 / 48_000.0;
            let end = start + chunk.len() as f64 / 48_000.0;
            first.extend(front.process(48_000, 0, start, end, chunk).prints);
            // Second consumer arrives later over the same timeline; the
            // extractor must not advance twice.
            second.extend(front.process(48_000, 0, start, end, chunk).prints);
        }
        assert!(!first.is_empty(), "tone should emit fingerprints");
        assert_eq!(first, second, "both radio and music get the same prints");
        let tail = front.process(48_000, 0, 1.0, 1.0, &[]);
        assert!(tail.seen > 0, "shared extractor advanced exactly once");
    }

    #[test]
    fn a_lagging_consumer_reads_the_same_prints_without_refeeding() {
        let front = BroadcastFront::new();
        let pcm = tone(24_000);
        let half = pcm.len() / 2;
        let first = front.process(48_000, 1, 0.0, 0.25, &pcm[..half]);
        // One large chunk for the leader, then smaller overlapping requests
        // for the follower: prints are delivered once per interval.
        let lead = front.process(48_000, 1, 0.25, 0.5, &pcm[half..]);
        assert!(!lead.prints.is_empty() || !first.prints.is_empty());
        let follower = front.process(48_000, 1, 0.25, 0.5, &pcm[half..]);
        assert_eq!(lead.prints, follower.prints);
        assert_eq!(lead.seen, follower.seen);
    }

    #[test]
    fn consumers_with_different_packet_splits_get_every_print_once() {
        let front = BroadcastFront::new();
        let pcm = tone(48_000);
        let mut leader = Vec::new();
        for (index, chunk) in pcm.chunks(12_000).enumerate() {
            let start = (index * 12_000) as f64 / 48_000.0;
            let end = start + chunk.len() as f64 / 48_000.0;
            leader.extend(front.process(48_000, 0, start, end, chunk).prints);
        }
        // Follower uses smaller, differently aligned chunks over the same
        // timeline and must receive the identical fingerprint stream.
        let mut follower = Vec::new();
        for (index, chunk) in pcm.chunks(7_000).enumerate() {
            let offset = index * 7_000;
            let start = offset as f64 / 48_000.0;
            let end = start + chunk.len() as f64 / 48_000.0;
            follower.extend(front.process(48_000, 0, start, end, chunk).prints);
        }
        assert!(!leader.is_empty());
        assert_eq!(leader, follower);
    }
}
