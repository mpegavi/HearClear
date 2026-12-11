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
        (!self.audio_id.is_empty())
            .then(|| (self.audio_id.as_str(), self.offset + (now - self.start)))
    }
}

/// A label file: the regions plus the recording length they are checked against.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Labels {
    pub regions: Vec<Region>,
}

/// What went wrong reading a label file.
#[derive(Debug)]
pub enum LabelsError {
    Json(String),
    Layout(LabelError),
}

impl std::fmt::Display for LabelsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(message) => f.write_str(message),
            Self::Layout(error) => error.fmt(f),
        }
    }
}

impl Labels {
    /// Read a label file and refuse one that cannot be scored.
    ///
    /// Validation happens here rather than at each use site, because a label
    /// file that is scored wrongly is worse than one that is rejected: the
    /// numbers look plausible and the region carrying the mistake is the one
    /// the change under test was meant to fix.
    pub fn read(json: &str) -> Result<Self, LabelsError> {
        let labels: Self =
            serde_json::from_str(json).map_err(|error| LabelsError::Json(error.to_string()))?;
        validate(&labels.regions, None).map_err(LabelsError::Layout)?;
        if labels.regions.iter().any(|region| {
            !region.start.is_finite() || !region.end.is_finite() || !region.offset.is_finite()
        }) {
            return Err(LabelsError::Json("Need finite region times".into()));
        }
        Ok(labels)
    }

    /// Check the labels against the recording they describe.
    pub fn check_duration(&self, duration: f64) -> Result<(), LabelError> {
        validate(&self.regions, Some(duration))
    }

    /// The region covering `time`, if any.
    pub fn at(&self, time: f64) -> Option<usize> {
        self.regions
            .iter()
            .position(|region| region.start <= time && time < region.end)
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

/// Why a set of labels cannot be scored.
///
/// Upstream refuses a file it cannot score rather than scoring it wrongly: the
/// regions must be ordered, must not overlap, must not reach past the recording,
/// and an ambiguous region cannot name one recording as the only right answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LabelError {
    /// The recording is shorter than the labels claim.
    PastEnd { index: usize },
    /// A region reaches its predecessor, so two labels would score one tick.
    OutOfOrder { index: usize },
    /// `start` is not before `end`.
    Empty { index: usize },
    /// An ambiguous region cannot say which recording is correct.
    AmbiguousWithRecording { index: usize },
    /// Nothing was labelled.
    NoRegions,
}

impl std::fmt::Display for LabelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PastEnd { index } => write!(f, "Region {index} ends after the recording"),
            Self::OutOfOrder { index } => {
                write!(
                    f,
                    "Region {index} does not start after region {} ends",
                    index - 1
                )
            }
            Self::Empty { index } => write!(f, "Region {index} needs start < end"),
            Self::AmbiguousWithRecording { index } => {
                write!(
                    f,
                    "An ambiguous region cannot name one recording (region {index})"
                )
            }
            Self::NoRegions => write!(f, "No regions labelled"),
        }
    }
}

/// Check that these labels can be scored at all.
///
/// `duration` is the recording length in seconds, or `None` to skip the length
/// check. Upstream allows the last region to exceed it by up to 10 ms, because
/// a label boundary and the recording length are both rounded.
pub fn validate(regions: &[Region], duration: Option<f64>) -> Result<(), LabelError> {
    if regions.is_empty() {
        return Err(LabelError::NoRegions);
    }
    let mut previous_end = f64::NEG_INFINITY;
    for (index, region) in regions.iter().enumerate() {
        if !(region.start < region.end) {
            return Err(LabelError::Empty { index });
        }
        if region.start < previous_end {
            return Err(LabelError::OutOfOrder { index });
        }
        if region.ambiguous && !region.audio_id.is_empty() {
            return Err(LabelError::AmbiguousWithRecording { index });
        }
        if duration.is_some_and(|duration| region.end > duration + 0.01) {
            return Err(LabelError::PastEnd { index });
        }
        previous_end = region.end;
    }
    Ok(())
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

/// Absolute position error, in seconds, when the right recording is locked.
///
/// `score_at` folds this into Correct / WrongTimeline; this keeps the raw
/// number so a run can report median / p95 / max offset like upstream.
pub fn offset_error(region: &Region, now: f64, observed: Option<(&str, f64)>) -> Option<f64> {
    if region.ambiguous {
        return None;
    }
    let (id, expected) = region.expected(now)?;
    let (found, position) = observed?;
    (found == id).then(|| (position - expected).abs())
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
    fn offset_error_reports_the_position_gap_only_for_the_right_recording() {
        let region = region();
        let error = offset_error(&region, 11.0, Some(("song-a", 101.2))).unwrap();
        assert!((error - 0.2).abs() < 1e-9, "{error}");
        assert_eq!(offset_error(&region, 11.0, Some(("song-b", 101.0))), None);
        assert_eq!(offset_error(&region, 11.0, None), None);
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

    fn spaced(regions: &[(f64, f64)]) -> Vec<Region> {
        regions
            .iter()
            .map(|(start, end)| Region {
                start: *start,
                end: *end,
                ..region()
            })
            .collect()
    }

    #[test]
    fn labels_are_refused_when_the_recording_ends_first() {
        // A label past the end would score ticks that never arrive, so the
        // region silently looks unfinished instead of wrong.
        let regions = spaced(&[(1.0, 4.0), (5.0, 9.0)]);
        assert_eq!(
            validate(&regions, Some(6.0)),
            Err(LabelError::PastEnd { index: 1 })
        );
        // Ten milliseconds of slack covers a rounded boundary.
        assert_eq!(validate(&regions, Some(8.995)), Ok(()));
    }

    #[test]
    fn labels_are_refused_when_two_regions_claim_one_tick() {
        // Overlapping labels make the answer ambiguous: `position` finds the
        // first match, so the second region would silently lose its ticks.
        assert_eq!(
            validate(&spaced(&[(1.0, 5.0), (4.0, 8.0)]), None),
            Err(LabelError::OutOfOrder { index: 1 })
        );
        // The same holds when the file lists the later region first.
        assert_eq!(
            validate(&spaced(&[(6.0, 8.0), (1.0, 5.0)]), None),
            Err(LabelError::OutOfOrder { index: 1 })
        );
        // Touching at a boundary is fine.
        assert_eq!(validate(&spaced(&[(1.0, 5.0), (5.0, 8.0)]), None), Ok(()));
    }

    #[test]
    fn labels_are_refused_when_a_region_is_empty() {
        assert_eq!(
            validate(&spaced(&[(1.0, 1.0)]), None),
            Err(LabelError::Empty { index: 0 })
        );
        assert_eq!(
            validate(&spaced(&[(3.0, 2.0)]), None),
            Err(LabelError::Empty { index: 0 })
        );
    }

    #[test]
    fn an_ambiguous_region_cannot_also_name_the_right_recording() {
        // Ambiguous means "either answer is acceptable". Naming one
        // contradicts that and would hide every lock on the other.
        let mut regions = spaced(&[(1.0, 4.0)]);
        regions[0].ambiguous = true;
        assert_eq!(
            validate(&regions, None),
            Err(LabelError::AmbiguousWithRecording { index: 0 })
        );
    }

    #[test]
    fn a_label_file_that_cannot_be_scored_is_rejected_on_read() {
        // The file is read where the mistake is still visible. Scoring a bad
        // file would move its ticks onto whichever region matched first.
        let overlapping = r#"{"regions":[
            {"start":1.0,"end":5.0,"audio_id":"a"},
            {"start":4.0,"end":8.0,"audio_id":"b"}]}"#;
        assert_eq!(
            Labels::read(overlapping)
                .err()
                .map(|error| error.to_string()),
            Some("Region 1 does not start after region 0 ends".into())
        );
        let past_end = r#"{"regions":[{"start":1.0,"end":5.0,"audio_id":"a"}]}"#;
        let labels = Labels::read(past_end).unwrap();
        assert_eq!(
            labels.check_duration(3.0),
            Err(LabelError::PastEnd { index: 0 })
        );
        assert_eq!(labels.check_duration(5.0), Ok(()));
    }

    #[test]
    fn a_good_label_file_finds_the_region_covering_a_time() {
        let text = r#"{"regions":[
            {"start":1.0,"end":5.0,"audio_id":"a"},
            {"start":6.0,"end":8.0,"audio_id":"b","offset":30.0}]}"#;
        let labels = Labels::read(text).unwrap();
        assert_eq!(labels.at(2.0), Some(0));
        // The end of a region is exclusive, so a gap belongs to neither.
        assert_eq!(labels.at(5.0), None);
        assert_eq!(labels.at(7.5), Some(1));
        assert_eq!(labels.at(9.0), None);
    }

    #[test]
    fn an_empty_label_file_is_refused() {
        assert_eq!(validate(&[], None), Err(LabelError::NoRegions));
    }

    #[test]
    fn precision_is_undefined_without_an_answer() {
        assert_eq!(RegionScore::default().precision(), None);
        let mut only_misses = RegionScore::default();
        only_misses.record(Outcome::Missed);
        assert_eq!(only_misses.precision(), None);
    }
}
