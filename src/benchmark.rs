//! Score replayed audio against labelled regions, the same way upstream's
//! `benchmark.py` does.
//!
//! The point is to tell the two failure modes apart. A wrong recording puts
//! text that does not belong on screen; a right recording on a wrong clock puts
//! the right words up at the wrong moment. They are counted separately, because
//! only the first one is a lie.

use serde::{Deserialize, Serialize};

/// How far the reported position may sit from the labelled one.
pub const OFFSET_TOLERANCE: f64 = 0.2;

/// One stretch of audio whose correct answer is known.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Region {
    /// Seconds from the start of the recording.
    pub start: f64,
    pub end: f64,
    /// The recording that should be matched, empty when nothing should be.
    #[serde(default)]
    pub audio_id: String,
    /// Where in that recording `start` lands.
    #[serde(default)]
    pub offset: f64,
    /// Recognition is not expected to settle inside this region.
    #[serde(default)]
    pub ambiguous: bool,
}

impl Region {
    /// What a correct answer at `now` looks like.
    fn expected(&self, now: f64) -> Option<(&str, f64)> {
        (!self.audio_id.is_empty()).then(|| {
            (
                self.audio_id.as_str(),
                self.offset + (now - self.start),
            )
        })
    }
}

/// How one region scored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RegionScore {
    pub ticks: u64,
    /// Locked on the right recording, at the right position.
    pub correct: u64,
    /// Locked on a different recording.
    pub wrong_id: u64,
    /// Right recording, position off by more than the tolerance.
    pub wrong_timeline: u64,
    /// Nothing shown although a recording was expected. Not an error.
    pub missed: u64,
    /// Something shown although nothing was expected.
    pub false_positive: u64,
}

impl RegionScore {
    /// Every tick that showed a wrong answer. The number to drive down.
    pub fn wrong(&self) -> u64 {
        self.wrong_id + self.wrong_timeline + self.false_positive
    }

    /// Count one observation. Each outcome lands in exactly one counter.
    pub fn record(&mut self, outcome: Outcome) {
        self.ticks += u64::from(outcome != Outcome::Unlabelled);
        match outcome {
            Outcome::Correct => self.correct += 1,
            Outcome::WrongId => self.wrong_id += 1,
            Outcome::WrongTimeline => self.wrong_timeline += 1,
            Outcome::Missed => self.missed += 1,
            Outcome::FalsePositive => self.false_positive += 1,
            Outcome::Unlabelled => {}
        }
    }

    /// Correct answers as a share of the ticks where a recording was expected.
    ///
    /// Silence is scored as a miss, not a wrong answer, so this can stay high
    /// while text is still occasionally wrong; that is why `wrong` matters too.
    pub fn precision(&self) -> Option<f64> {
        let expected = self.correct + self.wrong_id + self.wrong_timeline;
        (expected > 0).then(|| self.correct as f64 / expected as f64)
    }
}

/// The outcome of one observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Correct,
    WrongId,
    WrongTimeline,
    Missed,
    FalsePositive,
    /// No label here, so nothing is counted.
    Unlabelled,
}

/// Score one observation at `now`.
pub fn score_at(region: &Region, now: f64, observed: Option<(&str, f64)>) -> Outcome {
    // An ambiguous region says recognition cannot settle here, so nothing inside
    // it is scored as a mistake.
    if region.ambiguous {
        return Outcome::Unlabelled;
    }
    match (region.expected(now), observed) {
        (None, None) => Outcome::Unlabelled,
        (None, Some(_)) => Outcome::FalsePositive,
        (Some(_), None) => Outcome::Missed,
        (Some((id, expected)), Some((found, position))) => {
            if found != id {
                Outcome::WrongId
            } else if (position - expected).abs() <= OFFSET_TOLERANCE {
                Outcome::Correct
            } else {
                Outcome::WrongTimeline
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> Region {
        Region {
            start: 10.0,
            end: 14.0,
            audio_id: "song-a".into(),
            offset: 100.0,
            ambiguous: false,
        }
    }

    #[test]
    fn the_right_recording_on_the_right_clock_is_correct() {
        // At 11 s the label expects 101 s into the recording.
        assert_eq!(
            score_at(&region(), 11.0, Some(("song-a", 101.1))),
            Outcome::Correct
        );
        // Just inside the tolerance.
        assert_eq!(
            score_at(&region(), 11.0, Some(("song-a", 101.19))),
            Outcome::Correct
        );
    }

    #[test]
    fn a_right_recording_on_a_wrong_clock_is_its_own_failure() {
        assert_eq!(
            score_at(&region(), 11.0, Some(("song-a", 102.0))),
            Outcome::WrongTimeline
        );
    }

    #[test]
    fn a_different_recording_is_a_wrong_id() {
        assert_eq!(
            score_at(&region(), 11.0, Some(("song-b", 101.0))),
            Outcome::WrongId
        );
    }

    #[test]
    fn silence_where_a_recording_was_expected_is_only_a_miss() {
        assert_eq!(score_at(&region(), 11.0, None), Outcome::Missed);
        // A miss is not counted as wrong.
        assert_eq!(RegionScore::default().wrong(), 0);
    }

    #[test]
    fn anything_shown_where_nothing_was_expected_is_wrong() {
        let empty = Region {
            audio_id: String::new(),
            ..region()
        };
        assert_eq!(
            score_at(&empty, 11.0, Some(("song-a", 101.0))),
            Outcome::FalsePositive
        );
        assert_eq!(score_at(&empty, 11.0, None), Outcome::Unlabelled);
    }

    #[test]
    fn an_ambiguous_region_never_counts_a_lock_as_wrong() {
        let ambiguous = Region {
            ambiguous: true,
            ..region()
        };
        assert_eq!(
            score_at(&ambiguous, 11.0, Some(("song-b", 0.0))),
            Outcome::Unlabelled
        );
        assert_eq!(score_at(&ambiguous, 11.0, None), Outcome::Unlabelled);
        // The same holds when the region does not name a recording at all:
        // a lock there is not a false positive, because the label is unknown.
        let unknown = Region {
            ambiguous: true,
            audio_id: String::new(),
            ..region()
        };
        assert_eq!(
            score_at(&unknown, 11.0, Some(("song-a", 101.0))),
            Outcome::Unlabelled
        );
    }

    #[test]
    fn each_observation_lands_in_exactly_one_counter() {
        let mut score = RegionScore::default();
        for outcome in [
            Outcome::Correct,
            Outcome::Correct,
            Outcome::WrongId,
            Outcome::WrongTimeline,
            Outcome::Missed,
            Outcome::FalsePositive,
            Outcome::Unlabelled,
        ] {
            score.record(outcome);
        }
        // The unlabelled tick is not counted at all.
        assert_eq!(score.ticks, 6);
        assert_eq!(score.correct, 2);
        assert_eq!(score.wrong_id, 1);
        assert_eq!(score.wrong_timeline, 1);
        assert_eq!(score.missed, 1);
        assert_eq!(score.false_positive, 1);
        assert_eq!(score.wrong(), 3);
        // Two of the four answers that carried text were right.
        assert_eq!(score.precision(), Some(0.5));
    }

    #[test]
    fn precision_is_undefined_without_an_answer() {
        assert_eq!(RegionScore::default().precision(), None);
        let mut only_misses = RegionScore::default();
        only_misses.record(Outcome::Missed);
        assert_eq!(only_misses.precision(), None);
    }
}
