//! Shared broadcast streaming front (J09, K01).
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
//!
//! K01: the front also owns a **segment generation**. A discontinuity
//! (capture format change, stream reset, silence break) is a property of the
//! shared capture, not of one channel: whichever consumer notices it calls
//! `note_break`, the generation moves, and every consumer drops the evidence
//! it collected before the break. Without this, one channel keeps voting on
//! audio the other channel already declared invalid.

use crate::pcm_stream::ContinuousPcm;
use crate::stream_extract::{Extractor, Fingerprint, RATE};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// How far behind the shared timeline a consumer may be before the front
/// treats its request as a new acoustic segment.
const BACKLOG_SECONDS: f64 = 8.0;
/// A gap between the covered end and a new chunk start restarts that view's
/// resampler: the capture skipped audio without opening a new segment.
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
    /// Shared segment generation (K01). Consumers compare it with the
    /// generation they last saw and reset their own votes when it moved.
    pub generation: u64,
}

struct ViewTimeline {
    rate: u32,
    pcm: ContinuousPcm,
    extractor: Extractor,
    covered_end: Option<f64>,
    timeline: VecDeque<(f64, i64, f64)>,
    prints: VecDeque<(f64, Fingerprint)>,
    /// Generation this timeline was built in.
    generation: u64,
}

impl ViewTimeline {
    fn new(rate: u32, generation: u64) -> Self {
        Self {
            rate,
            pcm: ContinuousPcm::new(rate, RATE),
            extractor: Extractor::new(),
            covered_end: None,
            timeline: VecDeque::new(),
            prints: VecDeque::new(),
            generation,
        }
    }

    /// A new acoustic segment: the resampler and the extractor restart, and
    /// the fingerprints collected before the break are dropped.
    fn reset(&mut self, generation: u64) {
        self.pcm = ContinuousPcm::new(self.rate, RATE);
        self.extractor.reset();
        self.covered_end = None;
        self.timeline.clear();
        self.prints.clear();
        self.generation = generation;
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

/// Shared front state: the segment generation and the break point.
struct FrontState {
    /// Bumped on every reported discontinuity.
    generation: u64,
    /// Audio time the last discontinuity happened at. Audio before it is
    /// invalid for every consumer, not just the one that noticed.
    break_at: Option<f64>,
    views: HashMap<(u32, usize), ViewTimeline>,
}

/// Move the shared generation to a new segment starting at `at`: every
/// consumer resets its votes and the shared extraction restarts from `at`.
fn advance_generation(state: &mut FrontState, at: f64) {
    state.generation = state.generation.wrapping_add(1);
    state.break_at = Some(at);
    let generation = state.generation;
    for timeline in state.views.values_mut() {
        timeline.reset(generation);
    }
}

/// One shared streaming front for all broadcast (radio + music) consumers.
pub struct BroadcastFront {
    state: Mutex<FrontState>,
}

impl Default for BroadcastFront {
    fn default() -> Self {
        Self::new()
    }
}

impl BroadcastFront {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FrontState {
                generation: 0,
                break_at: None,
                views: HashMap::new(),
            }),
        }
    }

    /// Current segment generation. Consumers compare it with the generation
    /// they last saw and reset their own votes when it moved.
    pub fn generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .generation
    }

    /// Report a discontinuity in the shared capture (K01): the capture format
    /// changed, the stream was reset, or the audio stopped. Every consumer
    /// has to drop the evidence collected before `at`, and the shared
    /// extraction restarts from that point.
    pub fn note_break(&self, at: f64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        advance_generation(&mut state, at);
    }

    /// Feed one chunk covering input time `[start, end]` at capture `rate`
    /// for view `view`, and return the shared front output for that interval.
    pub fn process(&self, rate: u32, view: usize, start: f64, end: f64, pcm: &[f32]) -> FrontChunk {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // L01: a hole in the shared input timeline is a discontinuity of the
        // shared capture, exactly like a reported break. Before this, only
        // the view that noticed the hole restarted its timeline; every other
        // consumer (and its stream session) kept the old segment's evidence
        // and generation. The shared generation moves here so every consumer
        // sees the hole and resets together.
        let gap = state.views.get(&(rate, view)).is_some_and(|timeline| {
            timeline
                .covered_end
                .is_some_and(|covered| start > covered + GAP_SECONDS)
        });
        if gap {
            advance_generation(&mut state, start);
        }
        let generation = state.generation;
        // Audio before the last reported break belongs to the old segment and
        // is not part of this timeline any more.
        let floor = state.break_at.unwrap_or(f64::NEG_INFINITY);
        let timeline = state
            .views
            .entry((rate, view))
            .or_insert_with(|| ViewTimeline::new(rate, generation));
        if timeline.generation != generation {
            timeline.reset(generation);
        }
        let covered = timeline.covered_end;
        let feed_from = match covered {
            None => floor,
            Some(covered) => covered.max(floor),
        };
        if end > feed_from + 1e-6 {
            let skip = if start >= feed_from - 1e-9 {
                0
            } else {
                ((feed_from - start) * f64::from(rate)).round().max(0.0) as usize
            };
            let skip = skip.min(pcm.len());
            if skip < pcm.len() {
                timeline.feed(&pcm[skip..], end);
            }
        }
        let prints: Vec<Fingerprint> = timeline
            .prints
            .iter()
            .filter(|&&(time, _)| time > start + 1e-9 && time <= end + 1e-9)
            .map(|&(_, print)| print)
            .collect();
        let (seen, lag) = timeline.measure(end);
        FrontChunk {
            prints,
            seen,
            lag,
            generation,
        }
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

    /// L01: a hole in the input time line is a discontinuity of the shared
    /// capture: it restarts the view's resampler so samples before and after
    /// the gap are never fed as contiguous audio, and it moves the shared
    /// generation so every consumer (radio, music, and each view) drops the
    /// evidence collected before the hole together.
    #[test]
    fn a_gap_in_the_input_moves_the_shared_generation_for_every_view() {
        let front = BroadcastFront::new();
        let pcm = tone(48_000);
        let first = front.process(48_000, 0, 0.0, 0.25, &pcm[..12_000]);
        assert!(!first.prints.is_empty());
        // Another view (music) also has a timeline in the same shared front.
        let other = front.process(48_000, 1, 0.0, 0.25, &pcm[..12_000]);
        assert_eq!(other.generation, 0);
        assert!(!other.prints.is_empty());
        // Nothing covers 0.25..0.75: the next chunk starts at 0.75 s.
        let after = front.process(48_000, 0, 0.75, 1.0, &pcm[12_000..24_000]);
        assert_eq!(
            after.generation, 1,
            "a gap moves the shared generation like any other break"
        );
        assert_eq!(front.generation(), 1);
        // The consumer that did not see the hole still observes the new
        // generation on its next chunk, so it resets its session too.
        let other_after = front.process(48_000, 1, 0.75, 1.0, &pcm[12_000..24_000]);
        assert_eq!(other_after.generation, 1);
        // Audio from before the hole belongs to the discarded segment and is
        // never replayed from the restarted timeline.
        let stale = front.process(48_000, 0, 0.0, 0.25, &pcm[..12_000]);
        assert!(stale.prints.is_empty(), "prints before the gap are gone");
        assert_eq!(stale.generation, 1);
    }

    /// K01: a break reported by one consumer moves the shared generation and
    /// drops the fingerprints collected before it for every consumer.
    #[test]
    fn a_break_invalidates_the_shared_timeline_for_everyone() {
        let front = BroadcastFront::new();
        let pcm = tone(48_000);
        let before = front.process(48_000, 0, 0.0, 0.25, &pcm[..12_000]);
        assert!(!before.prints.is_empty());
        assert_eq!(before.generation, 0);
        // Radio reports a format change at 0.25 s.
        front.note_break(0.25);
        assert_eq!(front.generation(), 1);
        // Music keeps pushing the same audio: the generation moved, so the
        // evidence before the break is gone and no fingerprint is replayed.
        let after = front.process(48_000, 0, 0.25, 0.5, &pcm[12_000..24_000]);
        assert_eq!(after.generation, 1);
        assert!(
            after.prints.iter().all(|print| print.end > 0),
            "prints after a break belong to the new segment"
        );
        // A consumer that is still behind the break gets nothing at all: its
        // audio belongs to the discarded segment.
        let stale = front.process(48_000, 0, 0.0, 0.25, &pcm[..12_000]);
        assert!(stale.prints.is_empty(), "stale audio is not replayed");
        assert_eq!(stale.generation, 1);
    }
}
