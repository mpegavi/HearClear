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

// ── Replay scoring over labelled instances ───────────────────────────────
//
// The region scorer above answers one question per tick: does what is on
// screen match the region we are inside? A replay of a whole session asks
// more of it. The same recording can start again later, two lanes can carry
// it at once, and a stretch of silence is not a mistake at all. The types
// below score that shape of question. They sit next to the old ones instead
// of on top of them, so `--score` keeps every number it reports today.

/// The lane the matcher plays its own line on.
pub const MAIN_LANE: &str = "main";

/// The lane a partner speaks on.
pub const SECOND_LANE: &str = "second";

/// How far outside its window a detection may fall and still be judged.
pub const TIME_SLOP: f64 = 0.2;

/// How far ahead of an instance a prediction may be made.
pub const PREDICT_LEAD: f64 = 1.5;

/// How much of a recording a label file covers.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Coverage {
    /// Only the labelled windows are judged. A detection outside them is
    /// counted but neither rewarded nor punished.
    #[default]
    Partial,
    /// The label file covers the whole recording, so a detection outside
    /// every labelled window is a false positive.
    Full,
}

/// The rhythm a recording is fed to the matcher in.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Pace {
    /// A live feed: the segment arrives in slices and the wall clock is kept
    /// in step with it, the way the game feeds the matcher.
    Realtime,
    /// A fast replay: the segment is handed over faster than the wall clock
    /// runs, and the matcher is free to jump ahead to the best anchor.
    #[default]
    Offline,
}

fn main_lane() -> String {
    MAIN_LANE.to_string()
}

fn first_occurrence() -> u32 {
    1
}

fn allowed() -> bool {
    true
}

/// One labelled instance: a recording playing at a known time, in a known
/// lane, for a known stretch.
#[derive(Clone, Debug, Deserialize)]
pub struct Truth {
    /// The channel the instance belongs to; empty means any channel.
    #[serde(default)]
    pub channel: String,
    /// The lane the instance belongs to: "main" or "second".
    #[serde(default = "main_lane")]
    pub lane: String,
    /// The recording that should be matched.
    #[serde(default)]
    pub audio_id: String,
    /// Which playing of that recording this is; the first one is 1.
    #[serde(default = "first_occurrence")]
    pub occurrence: u32,
    /// Seconds from the start of the recording.
    pub start: f64,
    /// Seconds from the start of the recording.
    pub end: f64,
    /// Where in the recording `start` lands.
    #[serde(default, alias = "offset")]
    pub reference: f64,
    /// Other names the same recording may be reported under.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Whether a predicted answer (one that was not acoustically confirmed)
    /// may satisfy this instance.
    #[serde(default = "allowed")]
    pub allow_prediction: bool,
    /// Whether this stretch is one where nothing should be reported.
    #[serde(default)]
    pub negative: bool,
}

impl Truth {
    /// Whether this instance asks for silence rather than for a recording.
    pub fn is_negative(&self) -> bool {
        self.negative || self.audio_id.is_empty()
    }

    /// Whether `found` names the recording this instance is about.
    pub fn names(&self, found: &str) -> bool {
        self.audio_id == found || self.aliases.iter().any(|alias| alias == found)
    }

    /// Where in the recording the answer should sit at `now`.
    pub fn expected_position(&self, now: f64) -> f64 {
        self.reference + (now - self.start)
    }
}

/// A label file for the replay scorer.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MultiLabels {
    /// The rhythm to replay in, when the caller does not say.
    #[serde(default)]
    pub pace: Option<Pace>,
    /// The slice length of a replay, in seconds.
    #[serde(default)]
    pub interval: Option<f64>,
    /// How much of the recording the file covers.
    #[serde(default)]
    pub coverage: Coverage,
    /// The instances. The old key "regions" is accepted as well.
    #[serde(default, alias = "regions")]
    pub instances: Vec<Truth>,
}

/// What went wrong reading a replay label file.
#[derive(Debug)]
pub enum MultiLabelError {
    Json(String),
    Layout(String),
}

impl std::fmt::Display for MultiLabelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(message) => f.write_str(message),
            Self::Layout(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for MultiLabelError {}

impl MultiLabels {
    /// Read a replay label file and refuse one that cannot be scored.
    pub fn read(json: &str) -> Result<Self, MultiLabelError> {
        let labels: Self =
            serde_json::from_str(json).map_err(|error| MultiLabelError::Json(error.to_string()))?;
        labels.validate()?;
        Ok(labels)
    }

    /// Check that every instance can be scored.
    ///
    /// Overlapping instances are allowed on purpose: two lanes, or the same
    /// recording starting again while the previous one is still ringing out,
    /// are exactly what this scorer is here for.
    pub fn validate(&self) -> Result<(), MultiLabelError> {
        for (index, instance) in self.instances.iter().enumerate() {
            if !(instance.start < instance.end) {
                return Err(MultiLabelError::Layout(format!(
                    "instance {index} does not start before it ends"
                )));
            }
            if instance.start < 0.0 {
                return Err(MultiLabelError::Layout(format!(
                    "instance {index} starts before the recording"
                )));
            }
        }
        Ok(())
    }

    /// Check the instances against the length of the recording.
    pub fn check_duration(&self, duration: f64) -> Result<(), MultiLabelError> {
        for (index, instance) in self.instances.iter().enumerate() {
            if instance.end > duration + 0.01 {
                return Err(MultiLabelError::Layout(format!(
                    "instance {index} ends at {:.3}s, past the end of the recording ({:.3}s)",
                    instance.end, duration
                )));
            }
        }
        Ok(())
    }
}

/// One thing the matcher reported.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Detection {
    /// The channel that reported it.
    pub channel: String,
    /// The lane it was reported on: "main" or "second".
    pub lane: String,
    /// The recording that was recognised.
    pub audio_id: String,
    /// Where in that recording the answer sits.
    pub position: f64,
    /// The replay clock, in seconds from the start of the recording.
    pub time: f64,
    /// Whether the answer was predicted rather than acoustically confirmed.
    pub predicted: bool,
}

impl Detection {
    /// A confirmed answer on a lane.
    pub fn new(channel: &str, lane: &str, audio_id: &str, position: f64, time: f64) -> Self {
        Self {
            channel: channel.to_string(),
            lane: lane.to_string(),
            audio_id: audio_id.to_string(),
            position,
            time,
            predicted: false,
        }
    }

    /// The same answer, marked as a prediction.
    pub fn predicted(mut self) -> Self {
        self.predicted = true;
        self
    }
}

/// How one labelled instance fared.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TruthScore {
    pub channel: String,
    pub lane: String,
    pub audio_id: String,
    pub occurrence: u32,
    pub start: f64,
    pub end: f64,
    /// Whether some detection satisfied this instance.
    pub matched: bool,
    /// Whether the match came from a prediction.
    pub predicted: bool,
    /// How far the reported position sat from the labelled one, in seconds.
    pub position_error: Option<f64>,
    /// When the match was made, on the replay clock.
    pub matched_at: Option<f64>,
}

/// The totals of a replay.
#[derive(Clone, Debug, Default, Serialize)]
pub struct MultiScore {
    /// How many detections were reported in total.
    pub detections: u64,
    /// Detections that satisfied a labelled instance.
    pub correct: u64,
    /// How many of those were predictions.
    pub correct_predicted: u64,
    /// Detections naming the wrong recording inside a labelled window.
    pub wrong_id: u64,
    /// Detections naming the right recording at the wrong place or time.
    pub wrong_timeline: u64,
    /// Detections that should not have happened at all.
    pub false_positive: u64,
    /// Detections outside every labelled window of a partial label file.
    pub unlabelled: u64,
    /// How many instances the label file holds.
    pub truths: u64,
    /// How many of them were satisfied.
    pub matched: u64,
    /// How many of them were not.
    pub missed: u64,
    /// How many negative stretches the label file holds.
    pub negative_ranges: u64,
    /// Detections that landed inside a negative stretch.
    pub negative_violations: u64,
    /// The per-instance results, in the order they were labelled.
    pub instances: Vec<TruthScore>,
}

impl MultiScore {
    /// Of the detections that were judged, how many were right.
    pub fn precision(&self) -> Option<f64> {
        let judged = self.correct + self.wrong_id + self.wrong_timeline + self.false_positive;
        (judged > 0).then(|| self.correct as f64 / judged as f64)
    }

    /// Of the labelled instances, how many were satisfied.
    pub fn recall(&self) -> Option<f64> {
        (self.truths > 0).then(|| self.matched as f64 / self.truths as f64)
    }
}

/// Score a replay against the labelled instances.
///
/// Every detection is matched to at most one instance: the one it fits best.
/// A detection that would fit two overlapping instances therefore only ever
/// satisfies one of them, and the other one stays missed.
pub fn score_truths(
    instances: &[Truth],
    detections: &[Detection],
    coverage: Coverage,
) -> MultiScore {
    let mut score = MultiScore {
        detections: detections.len() as u64,
        ..MultiScore::default()
    };
    let mut results: Vec<TruthScore> = instances
        .iter()
        .map(|instance| TruthScore {
            channel: instance.channel.clone(),
            lane: instance.lane.clone(),
            audio_id: instance.audio_id.clone(),
            occurrence: instance.occurrence,
            start: instance.start,
            end: instance.end,
            ..TruthScore::default()
        })
        .collect();

    for detection in detections {
        match best_instance(instances, detection) {
            Some((index, error)) => {
                let instance = &instances[index];
                if error > OFFSET_TOLERANCE {
                    // The right recording, the wrong place in it.
                    score.wrong_timeline += 1;
                } else if detection.predicted && !instance.allow_prediction {
                    // A prediction is not an answer. The instance stays missed.
                    score.false_positive += 1;
                } else {
                    score.correct += 1;
                    if detection.predicted {
                        score.correct_predicted += 1;
                    }
                    let result = &mut results[index];
                    if !result.matched {
                        result.matched = true;
                        score.matched += 1;
                    }
                    if result.position_error.map_or(true, |best| error < best) {
                        result.position_error = Some(error);
                        result.matched_at = Some(detection.time);
                    }
                    result.predicted |= detection.predicted;
                }
            }
            None => {
                if in_negative(instances, detection) {
                    score.false_positive += 1;
                    score.negative_violations += 1;
                } else if in_window(instances, detection) {
                    score.wrong_id += 1;
                } else if coverage == Coverage::Full {
                    score.false_positive += 1;
                } else {
                    score.unlabelled += 1;
                }
            }
        }
    }

    for (index, instance) in instances.iter().enumerate() {
        if instance.is_negative() {
            score.negative_ranges += 1;
            continue;
        }
        score.truths += 1;
        if !results[index].matched {
            score.missed += 1;
        }
    }
    score.instances = results;
    score
}

/// The instance a detection fits best, with the position error in seconds.
fn best_instance(instances: &[Truth], detection: &Detection) -> Option<(usize, f64)> {
    let mut best: Option<(usize, f64)> = None;
    for (index, instance) in instances.iter().enumerate() {
        if instance.is_negative() {
            continue;
        }
        if !same_channel(&instance.channel, &detection.channel) {
            continue;
        }
        if !same_lane(&instance.lane, &detection.lane) {
            continue;
        }
        if !instance.names(&detection.audio_id) {
            continue;
        }
        // A prediction may be made before the line starts, so the clock is
        // clamped to the start of the instance: a guess made ahead of time is
        // held against the place that line starts in.
        let (expected, in_window) = if detection.predicted {
            (
                instance.reference + (detection.time - instance.start).max(0.0),
                detection.time >= instance.start - PREDICT_LEAD
                    && detection.time <= instance.end + TIME_SLOP,
            )
        } else {
            (
                instance.expected_position(detection.time),
                in_time(instance, detection.time),
            )
        };
        if !in_window {
            continue;
        }
        let error = (detection.position - expected).abs();
        let better = match best {
            None => true,
            Some((best_index, best_error)) => {
                if error < best_error - 1e-9 {
                    true
                } else if error > best_error + 1e-9 {
                    false
                } else {
                    // Two instances fit the same answer equally well: it
                    // belongs to the one that started later.
                    instance.start > instances[best_index].start
                }
            }
        };
        if better {
            best = Some((index, error));
        }
    }
    best
}

/// Whether a time falls inside an instance's window.
fn in_time(instance: &Truth, time: f64) -> bool {
    time >= instance.start - TIME_SLOP && time <= instance.end + TIME_SLOP
}

/// Whether the instance belongs to the channel that reported.
fn same_channel(instance: &str, detection: &str) -> bool {
    instance.is_empty() || instance == detection
}

/// Whether the instance belongs to the lane that reported.
fn same_lane(instance: &str, detection: &str) -> bool {
    instance.is_empty() || instance == detection
}

/// Whether the detection landed inside a stretch where nothing belongs.
fn in_negative(instances: &[Truth], detection: &Detection) -> bool {
    instances.iter().any(|instance| {
        instance.is_negative()
            && same_channel(&instance.channel, &detection.channel)
            && same_lane(&instance.lane, &detection.lane)
            && in_time(instance, detection.time)
    })
}

/// Whether the detection landed inside a stretch that asks for a recording.
fn in_window(instances: &[Truth], detection: &Detection) -> bool {
    instances.iter().any(|instance| {
        !instance.is_negative()
            && same_channel(&instance.channel, &detection.channel)
            && same_lane(&instance.lane, &detection.lane)
            && in_time(instance, detection.time)
    })
}

/// Replay a recording through the matcher and score what it reported.
///
/// The module lives beside the scoring types because that is what it is for:
/// a recording is fed to the four channels on one clock, and everything the
/// matcher says about it is turned into detections and scored.
pub mod replay {
    use super::{score_truths, Detection, MultiLabels, MultiScore, Pace, MAIN_LANE, SECOND_LANE};
    use crate::{
        radio::{Channel, Radio, Stream},
        wav::{Wav, WavViews},
        Result,
    };
    use serde::Serialize;
    use std::{
        path::{Path, PathBuf},
        rc::Rc,
        time::{Duration, Instant},
    };

    /// The slice length a replay uses when the caller does not say.
    pub const DEFAULT_INTERVAL: f64 = 0.5;

    /// The channel a mixed-in recording is folded into when the caller does
    /// not name one: the police line.
    pub const DEFAULT_MIX_CHANNEL: &str = "police";

    /// The lane a mixed-in recording is reported on when the caller does not
    /// name one: the second lane.
    pub const DEFAULT_MIX_LANE: &str = SECOND_LANE;

    /// A recording folded into one channel of a replay.
    ///
    /// The mixed recording is heard on one channel together with the main
    /// recording, the way two lines share one channel. In the label file the
    /// main recording is the main lane ("main") of that channel and the mixed
    /// one is the second lane ("second"), so one channel can carry two
    /// instances at the same time.
    #[derive(Clone, Debug)]
    pub struct Mix {
        /// The recording to fold in.
        pub path: PathBuf,
        /// Where it starts, in seconds from the start of the main recording.
        pub offset: f64,
        /// How loud it is next to the main recording.
        pub gain: f64,
        /// The channel that hears it: "radio", "music", "npc" or "police".
        /// `None` means the police channel.
        pub channel: Option<String>,
        /// The lane the matcher reports it on: "main" or "second". `None`
        /// means the second lane.
        pub lane: Option<String>,
    }

    impl Mix {
        /// The channel this mix is folded into.
        pub fn channel(&self) -> Result<Channel> {
            let name = self.channel.as_deref().unwrap_or(DEFAULT_MIX_CHANNEL);
            channel_by_name(name).ok_or_else(|| format!("Unknown channel for a mix: {name}").into())
        }

        /// The lane the matcher reports this mix on.
        pub fn lane(&self) -> String {
            self.lane
                .clone()
                .unwrap_or_else(|| DEFAULT_MIX_LANE.to_string())
        }
    }

    /// The channel a name refers to.
    ///
    /// Both the short names the command line uses and the ids the radio uses
    /// are accepted.
    pub fn channel_by_name(name: &str) -> Option<Channel> {
        match name {
            "radio" => Some(Channel::Radio),
            "music" => Some(Channel::Music),
            "npc" => Some(Channel::Npc),
            "police" | "police_unified" => Some(Channel::Police),
            _ => None,
        }
    }

    /// A mixed-in recording, already read.
    #[derive(Clone, Debug)]
    pub struct Mixed {
        /// The recording it was read from.
        pub path: PathBuf,
        /// The channel that hears it.
        pub channel: Channel,
        /// Where it starts, in seconds from the start of the main recording.
        pub offset: f64,
        /// How loud it is next to the main recording.
        pub gain: f64,
        /// The lane the matcher reports it on.
        pub lane: String,
        /// The recording itself.
        pub views: WavViews,
    }

    impl Mixed {
        /// How long the mixed recording plays, in seconds.
        pub fn seconds(&self) -> f64 {
            self.views.frames as f64 / f64::from(self.views.rate)
        }

        /// Whether the mixed recording is playing at `time`.
        pub fn covers(&self, time: f64) -> bool {
            time >= self.offset && time < self.offset + self.seconds()
        }
    }

    /// The audio every channel is fed.
    ///
    /// The channels a mix names hear the main recording with the mixed one
    /// folded in; the other channels keep the main recording as it is. Only
    /// the mixed channels need a copy of the audio, so the rest share one.
    pub fn channel_views(base: &WavViews, mixes: &[Mixed]) -> Vec<(Channel, Rc<WavViews>)> {
        let shared = Rc::new(base.clone());
        let mut views: Vec<(Channel, Rc<WavViews>)> = Channel::ALL
            .iter()
            .map(|channel| (*channel, Rc::clone(&shared)))
            .collect();
        for mix in mixes {
            let Some((_, audio)) = views
                .iter_mut()
                .find(|(channel, _)| *channel == mix.channel)
            else {
                continue;
            };
            let mut own = (**audio).clone();
            own.mix(&mix.views, mix.offset, mix.gain);
            *audio = Rc::new(own);
        }
        views
    }

    /// How a recording is fed to the matcher.
    #[derive(Clone, Debug)]
    pub struct Plan {
        /// The rhythm: a live feed or a fast replay.
        pub pace: Pace,
        /// The slice length in seconds. `None` hands the whole segment over
        /// in one push.
        pub interval: Option<f64>,
        /// How fast the wall clock runs against the audio in the live pace.
        /// `0.0` does not wait at all.
        pub speed: f64,
        /// The recordings folded into the channels.
        pub mix: Vec<Mix>,
    }

    impl Default for Plan {
        fn default() -> Self {
            Self {
                pace: Pace::Offline,
                interval: Some(DEFAULT_INTERVAL),
                speed: 1.0,
                mix: Vec::new(),
            }
        }
    }

    /// What one channel did during the replay.
    #[derive(Clone, Debug, Serialize)]
    pub struct ChannelReport {
        pub channel: String,
        pub opened: bool,
        pub error: Option<String>,
    }

    /// What was folded into which channel.
    #[derive(Clone, Debug, Serialize)]
    pub struct MixReport {
        /// The recording that was folded in.
        pub path: String,
        /// The channel that heard it.
        pub channel: String,
        /// Where it starts, in seconds from the start of the main recording.
        pub offset: f64,
        /// How loud it was next to the main recording.
        pub gain: f64,
        /// The lane the matcher reports it on.
        pub lane: String,
        /// How long it plays, in seconds.
        pub seconds: f64,
    }

    /// Everything a replay produced.
    #[derive(Clone, Debug, Serialize)]
    pub struct Replay {
        pub pace: Pace,
        pub interval: Option<f64>,
        pub audio_seconds: f64,
        /// Wall-clock seconds the replay took.
        pub wall_seconds: f64,
        /// How many observations were taken: one per channel and tick.
        pub observations: u64,
        pub channels: Vec<ChannelReport>,
        /// The recordings that were folded into the channels.
        pub mixes: Vec<MixReport>,
        pub detections: Vec<Detection>,
        pub score: MultiScore,
    }

    /// Feed a recording to the matcher and score what it reported.
    ///
    /// Every channel is fed the same clock, so a line that plays on the radio
    /// and the same line on the partner lane are judged against the same
    /// moment of the recording.
    pub fn replay(
        root: &Path,
        language: &str,
        wav_path: &Path,
        labels: &MultiLabels,
        plan: Plan,
    ) -> Result<Replay> {
        let mut wav = Wav::open(wav_path)?;
        let audio_seconds = wav.seconds();
        labels
            .check_duration(audio_seconds)
            .map_err(|error| error.to_string())?;
        // The channels are kept apart: the matcher is given the downmix and
        // every raw channel, the way the capture layer hands them over.
        let wav_views = wav.read_all_views()?;
        let frames = wav_views.frames;
        let rate = wav.rate;

        // The mixed-in recordings are read first: each one is folded into
        // the channel it names, together with the main recording.
        let mut mixes = Vec::new();
        for mix in &plan.mix {
            let mut other = Wav::open(&mix.path)?;
            let mut views = other.read_all_views()?;
            // A mixed recording that starts before the main one loses what
            // falls before it, and one that reaches past the end loses the
            // rest: what is heard is what fits, and the lane follows.
            let offset = mix.offset.max(0.0);
            if mix.offset < 0.0 {
                views.trim(-mix.offset, f64::INFINITY);
            }
            views.trim(0.0, (audio_seconds - offset).max(0.0));
            mixes.push(Mixed {
                path: mix.path.clone(),
                channel: mix.channel()?,
                offset,
                gain: mix.gain,
                lane: mix.lane(),
                views,
            });
        }
        let audio = channel_views(&wav_views, &mixes);

        let mut feeds: Vec<Feed> = Vec::new();
        let mut reports: Vec<ChannelReport> = Vec::new();
        for (channel, views) in &audio {
            match Radio::open_channel(root, language, *channel).and_then(|radio| radio.stream(rate))
            {
                Ok(stream) => {
                    reports.push(ChannelReport {
                        channel: channel.id().to_string(),
                        opened: true,
                        error: None,
                    });
                    feeds.push(Feed {
                        channel: *channel,
                        stream,
                        views: Rc::clone(views),
                    });
                }
                Err(error) => reports.push(ChannelReport {
                    channel: channel.id().to_string(),
                    opened: false,
                    error: Some(error.to_string()),
                }),
            }
        }
        let started = Instant::now();
        let mut detections: Vec<Detection> = Vec::new();
        let mut observations = 0u64;
        let mut lanes = LaneState::default();
        // A channel that could not be opened is not a reason to stop: the
        // report says which channel failed and why, and the other channels
        // are still scored.
        if !feeds.is_empty() {
            match plan.interval {
                // The whole segment in one push: the matcher jumps ahead to
                // the best anchor, and only the state at the end is judged.
                None => {
                    let end = frames as f64 / f64::from(rate);
                    push(&mut feeds, 0, frames, end)?;
                    observations += observe(&mut feeds, &mixes, end, &mut detections, &mut lanes);
                    wait_for(&started, end, plan.pace, plan.speed);
                }
                // The same segment, cut into slices, so the whole timeline can
                // be judged. In the live pace the wall clock is kept in step
                // with it.
                Some(interval) => {
                    let step = ((interval * f64::from(rate)).round() as usize).max(1);
                    let mut offset = 0usize;
                    let mut time = 0.0f64;
                    while offset < frames {
                        let take = step.min(frames - offset);
                        let end = time + take as f64 / f64::from(rate);
                        push(&mut feeds, offset, take, end)?;
                        offset += take;
                        time = end;
                        observations +=
                            observe(&mut feeds, &mixes, time, &mut detections, &mut lanes);
                        wait_for(&started, time, plan.pace, plan.speed);
                    }
                }
            }
        }

        let wall_seconds = started.elapsed().as_secs_f64();
        let score = score_truths(&labels.instances, &detections, labels.coverage);
        Ok(Replay {
            pace: plan.pace,
            interval: plan.interval,
            audio_seconds,
            wall_seconds,
            observations,
            channels: reports,
            mixes: mixes
                .iter()
                .map(|mix| MixReport {
                    path: mix.path.display().to_string(),
                    channel: mix.channel.id().to_string(),
                    offset: mix.offset,
                    gain: mix.gain,
                    lane: mix.lane.clone(),
                    seconds: mix.seconds(),
                })
                .collect(),
            detections,
            score,
        })
    }

    /// One channel of a replay: the matcher and the audio it is fed.
    struct Feed {
        /// The channel the matcher listens on.
        channel: Channel,
        /// The matcher itself.
        stream: Stream,
        /// The audio this channel is fed: the downmix first, then the raw
        /// channels.
        views: Rc<WavViews>,
    }

    /// Hand one slice of the recording to every channel.
    fn push(feeds: &mut [Feed], offset: usize, take: usize, end: f64) -> Result<()> {
        for feed in feeds.iter_mut() {
            let views = feed.views.views();
            let chunk: Vec<&[f32]> = views
                .iter()
                .map(|view| &view[offset..offset + take])
                .collect();
            feed.stream.push_views(&chunk, end)?;
        }
        Ok(())
    }

    /// Take what the matcher believes right now, on every channel.
    ///
    /// Returns how many channels were looked at: one observation per channel
    /// and tick, whether or not the channel had something to say.
    fn observe(
        feeds: &mut [Feed],
        mixes: &[Mixed],
        time: f64,
        detections: &mut Vec<Detection>,
        lanes: &mut LaneState,
    ) -> u64 {
        let mut count = 0;
        for feed in feeds.iter_mut() {
            let name = feed.channel.id().to_string();
            count += 1;
            if let Some((audio_id, position)) = feed.stream.locked(time) {
                let lane = lane_for(mixes, lanes, feed.channel, &audio_id, time);
                // A recording that is heard for the first time while a mix is
                // playing is the one the mix carried.
                if let Some(mix) = mix_at(mixes, feed.channel, time) {
                    if !lanes.seen(feed.channel, &audio_id) {
                        lanes.note_mixed(feed.channel, &mix.lane, &audio_id);
                    }
                }
                lanes.remember(feed.channel, &audio_id);
                detections.push(Detection {
                    channel: name.clone(),
                    lane,
                    audio_id,
                    position,
                    time,
                    predicted: false,
                });
            }
            if let Some((audio_id, position)) = feed.stream.partner_locked(time) {
                detections.push(Detection {
                    channel: name.clone(),
                    lane: SECOND_LANE.to_string(),
                    audio_id,
                    position,
                    time,
                    predicted: false,
                });
            }
            // A bridge answer is a guess, not a confirmation. It is reported
            // as a detection so the label file can say whether a guess may
            // count for an instance.
            if let Some(caption) = feed.stream.caption(time) {
                if caption.predicted {
                    let lane = lane_for(mixes, lanes, feed.channel, &caption.audio_id, time);
                    detections.push(Detection {
                        channel: name.clone(),
                        lane,
                        audio_id: caption.audio_id,
                        position: caption.cue.start,
                        time,
                        predicted: true,
                    });
                }
            }
        }
        count
    }

    /// The mix that is playing on a channel at a time.
    pub fn mix_at(mixes: &[Mixed], channel: Channel, time: f64) -> Option<&Mixed> {
        mixes
            .iter()
            .find(|mix| mix.channel == channel && mix.covers(time))
    }

    /// The lane a detection on a channel belongs to.
    ///
    /// A mixed-in recording is heard on the channel it was folded into, so
    /// what the matcher reports while that recording plays belongs to the
    /// lane of the mix.
    pub fn lane_at(mixes: &[Mixed], channel: Channel, time: f64) -> String {
        match mix_at(mixes, channel, time) {
            Some(mix) => mix.lane.clone(),
            None => MAIN_LANE.to_string(),
        }
    }

    /// The lane a detection belongs to, mix and history taken into account.
    ///
    /// While a mix is playing, the channel is on the lane of the mix. The
    /// matcher keeps reporting a line for a moment after it stopped, so a
    /// recording a mix carried stays on the lane of the mix for as long as it
    /// is reported.
    fn lane_for(
        mixes: &[Mixed],
        lanes: &LaneState,
        channel: Channel,
        audio_id: &str,
        time: f64,
    ) -> String {
        match mix_at(mixes, channel, time) {
            Some(mix) => mix.lane.clone(),
            None => lanes
                .mixed_lane(channel, audio_id)
                .unwrap_or(MAIN_LANE)
                .to_string(),
        }
    }

    /// What the matcher has reported so far, per channel.
    ///
    /// The ids that are heard for the first time while a mix is playing are
    /// the ones the mix carried: they are kept with the lane of that mix, so
    /// the reports that come after the mix ended are still judged on the lane
    /// the recording was heard on.
    #[derive(Default)]
    struct LaneState {
        /// The ids already reported on a channel.
        seen: Vec<(Channel, Vec<String>)>,
        /// The ids that were first heard while a mix was playing, with the
        /// lane of that mix.
        mixed: Vec<(Channel, String, Vec<String>)>,
    }

    impl LaneState {
        /// Whether this recording was already reported on this channel.
        fn seen(&self, channel: Channel, audio_id: &str) -> bool {
            self.seen
                .iter()
                .find(|(other, _)| *other == channel)
                .map(|(_, ids)| ids.iter().any(|id| id == audio_id))
                .unwrap_or(false)
        }

        /// Remember that this recording was reported on this channel.
        fn remember(&mut self, channel: Channel, audio_id: &str) {
            let index = match self.seen.iter().position(|(other, _)| *other == channel) {
                Some(index) => index,
                None => {
                    self.seen.push((channel, Vec::new()));
                    self.seen.len() - 1
                }
            };
            let (_, ids) = &mut self.seen[index];
            if !ids.iter().any(|id| id == audio_id) {
                ids.push(audio_id.to_string());
            }
        }

        /// Remember that this recording was first heard while a mix was
        /// playing on this channel.
        fn note_mixed(&mut self, channel: Channel, lane: &str, audio_id: &str) {
            let index = match self
                .mixed
                .iter()
                .position(|(other, other_lane, _)| *other == channel && other_lane == lane)
            {
                Some(index) => index,
                None => {
                    self.mixed.push((channel, lane.to_string(), Vec::new()));
                    self.mixed.len() - 1
                }
            };
            let (_, _, ids) = &mut self.mixed[index];
            if !ids.iter().any(|id| id == audio_id) {
                ids.push(audio_id.to_string());
            }
        }

        /// The lane a recording is heard on, when a mix carried it.
        fn mixed_lane(&self, channel: Channel, audio_id: &str) -> Option<&str> {
            self.mixed
                .iter()
                .find(|(other, _, ids)| *other == channel && ids.iter().any(|id| id == audio_id))
                .map(|(_, lane, _)| lane.as_str())
        }
    }

    /// Keep the wall clock in step with the audio clock in the live pace.
    ///
    /// The replay waits until the audio it has fed has really played: the
    /// wall clock follows the recording, so a slow machine makes the replay
    /// slower instead of making the matcher miss the line.
    fn wait_for(started: &Instant, audio_time: f64, pace: Pace, speed: f64) {
        if pace != Pace::Realtime || speed <= 0.0 {
            return;
        }
        let target = audio_time / speed;
        let elapsed = started.elapsed().as_secs_f64();
        if target > elapsed {
            std::thread::sleep(Duration::from_secs_f64(target - elapsed));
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

#[cfg(test)]
mod multi_tests {
    use super::*;

    /// A labelled instance on the radio channel's main lane.
    fn truth(audio_id: &str, start: f64, end: f64) -> Truth {
        Truth {
            channel: "radio".into(),
            lane: MAIN_LANE.into(),
            audio_id: audio_id.into(),
            occurrence: 1,
            start,
            end,
            reference: 0.0,
            aliases: Vec::new(),
            allow_prediction: true,
            negative: false,
        }
    }

    #[test]
    fn one_detection_satisfies_at_most_one_instance() {
        // Two playings of the same recording overlap. One answer cannot be
        // both of them, so the other one stays missed.
        let instances = vec![truth("a", 1.0, 3.0), truth("a", 2.0, 4.0)];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 0.0, 2.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 1);
        assert_eq!(score.matched, 1);
        assert_eq!(score.missed, 1);
        assert_eq!(score.truths, 2);
        // The answer belongs to the instance that started later.
        assert!(!score.instances[0].matched);
        assert!(score.instances[1].matched);
    }

    #[test]
    fn the_two_lanes_are_matched_separately() {
        let mut main = truth("a", 1.0, 3.0);
        main.lane = MAIN_LANE.into();
        let mut second = truth("a", 1.0, 3.0);
        second.lane = SECOND_LANE.into();
        let instances = vec![main, second];
        let detections = vec![
            Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0),
            Detection::new("radio", SECOND_LANE, "a", 1.0, 2.0),
        ];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 2);
        assert_eq!(score.matched, 2);
        assert_eq!(score.missed, 0);
        // A main lane answer never satisfies the second lane.
        let main_only = score_truths(
            &instances,
            &[Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0)],
            Coverage::Partial,
        );
        assert_eq!(main_only.matched, 1);
        assert_eq!(main_only.missed, 1);
    }

    #[test]
    fn an_alias_may_name_the_recording() {
        let mut instance = truth("a", 1.0, 3.0);
        instance.aliases = vec!["a-remaster".to_string()];
        let instances = vec![instance];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a-remaster", 1.0, 2.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 1);
        assert_eq!(score.matched, 1);
        assert_eq!(score.missed, 0);
    }

    #[test]
    fn a_negative_range_catches_a_detection() {
        let mut negative = truth("", 5.0, 7.0);
        negative.negative = true;
        let instances = vec![truth("a", 1.0, 3.0), negative];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 0.0, 6.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.false_positive, 1);
        assert_eq!(score.negative_violations, 1);
        assert_eq!(score.negative_ranges, 1);
        assert_eq!(score.correct, 0);
        assert_eq!(score.matched, 0);
        assert_eq!(score.missed, 1);
    }

    #[test]
    fn a_detection_outside_every_negative_range_is_not_one() {
        let mut negative = truth("", 5.0, 7.0);
        negative.negative = true;
        let instances = vec![truth("a", 1.0, 3.0), negative];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.negative_violations, 0);
        assert_eq!(score.false_positive, 0);
        assert_eq!(score.correct, 1);
        assert_eq!(score.matched, 1);
    }

    #[test]
    fn a_prediction_may_be_refused_by_the_label() {
        let mut instance = truth("a", 1.0, 3.0);
        instance.allow_prediction = false;
        let instances = vec![instance];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0).predicted()];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 0);
        assert_eq!(score.correct_predicted, 0);
        assert_eq!(score.false_positive, 1);
        assert_eq!(score.matched, 0);
        assert_eq!(score.missed, 1);
    }

    #[test]
    fn a_prediction_is_accepted_when_the_label_allows_it() {
        let instances = vec![truth("a", 1.0, 3.0)];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0).predicted()];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 1);
        assert_eq!(score.correct_predicted, 1);
        assert_eq!(score.matched, 1);
        assert_eq!(score.missed, 0);
    }

    #[test]
    fn the_right_recording_at_the_wrong_place_is_a_timeline_error() {
        let instances = vec![truth("a", 1.0, 3.0)];
        let detections = vec![Detection::new("radio", MAIN_LANE, "a", 9.0, 2.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.wrong_timeline, 1);
        assert_eq!(score.correct, 0);
        assert_eq!(score.missed, 1);
    }

    #[test]
    fn the_wrong_recording_inside_a_window_is_an_id_error() {
        let instances = vec![truth("a", 1.0, 3.0)];
        let detections = vec![Detection::new("radio", MAIN_LANE, "b", 1.0, 2.0)];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.wrong_id, 1);
        assert_eq!(score.correct, 0);
        assert_eq!(score.missed, 1);
    }

    #[test]
    fn a_full_label_file_judges_the_rest_of_the_recording() {
        let instances = vec![truth("a", 1.0, 3.0)];
        let detections = vec![Detection::new("radio", MAIN_LANE, "b", 0.0, 8.0)];
        let partial = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(partial.unlabelled, 1);
        assert_eq!(partial.false_positive, 0);
        let full = score_truths(&instances, &detections, Coverage::Full);
        assert_eq!(full.unlabelled, 0);
        assert_eq!(full.false_positive, 1);
    }

    #[test]
    fn a_label_file_reads_the_old_region_keys() {
        // The old region file is a valid instance file: the offset is the
        // reference, and the region key is accepted for the instance list.
        let text = r#"{"regions":[{"start":1.0,"end":5.0,"audio_id":"a","offset":30.0}]}"#;
        let labels = MultiLabels::read(text).unwrap();
        assert_eq!(labels.instances.len(), 1);
        assert_eq!(labels.instances[0].reference, 30.0);
        assert_eq!(labels.instances[0].lane, MAIN_LANE);
        assert_eq!(labels.instances[0].occurrence, 1);
        assert_eq!(labels.instances[0].allow_prediction, true);
    }

    #[test]
    fn a_label_file_may_carry_the_pace_and_the_coverage() {
        let text = r#"{"pace":"realtime","interval":0.25,"coverage":"full","instances":[]}"#;
        let labels = MultiLabels::read(text).unwrap();
        assert_eq!(labels.pace, Some(Pace::Realtime));
        assert_eq!(labels.interval, Some(0.25));
        assert_eq!(labels.coverage, Coverage::Full);
    }

    #[test]
    fn a_label_file_that_cannot_be_scored_is_refused() {
        assert!(
            MultiLabels::read(r#"{"instances":[{"start":2.0,"end":1.0,"audio_id":"a"}]}"#).is_err()
        );
        assert!(
            MultiLabels::read(r#"{"instances":[{"start":-1.0,"end":1.0,"audio_id":"a"}]}"#)
                .is_err()
        );
    }

    #[test]
    fn an_instance_that_ends_past_the_recording_is_refused() {
        let labels =
            MultiLabels::read(r#"{"instances":[{"start":1.0,"end":9.0,"audio_id":"a"}]}"#).unwrap();
        assert!(labels.check_duration(5.0).is_err());
        assert!(labels.check_duration(10.0).is_ok());
    }
}

#[cfg(test)]
mod replay_tests {
    use super::replay::{
        channel_views, lane_at, replay as run, Mix, Mixed, Plan, DEFAULT_MIX_CHANNEL,
        DEFAULT_MIX_LANE,
    };
    use super::*;
    use crate::builder::{synthesize, write_fixture};
    use crate::radio::Channel;
    use crate::wav::{write_pcm16, write_pcm16_stereo, Wav, WavViews};
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("hearclear-replay-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// A stereo copy of the fixture WAV, both channels carrying the mono mix.
    fn stereo_copy(dir: &Path) -> PathBuf {
        let mut wav = Wav::open(&dir.join("fixture.wav")).unwrap();
        let mut samples = Vec::new();
        wav.read(&mut samples, usize::MAX).unwrap();
        let stereo = dir.join("stereo.wav");
        write_pcm16_stereo(&stereo, wav.rate, &samples, &samples).unwrap();
        stereo
    }

    fn fixture_labels(dir: &Path) -> MultiLabels {
        let text = std::fs::read_to_string(dir.join("labels.json")).unwrap();
        MultiLabels::read(&text).unwrap()
    }

    #[test]
    fn a_replay_scores_every_instance_of_the_fixture() {
        let dir = scratch("e2e");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        assert_eq!(labels.instances.len(), 2);
        let report = run(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: Some(0.25),
                speed: 1.0,
                mix: Vec::new(),
            },
        )
        .unwrap();
        assert!(report
            .channels
            .iter()
            .any(|channel| channel.channel == "radio" && channel.opened));
        assert!(report.observations > 0);
        assert_eq!(report.score.truths, 2);
        assert_eq!(
            report.score.matched, 2,
            "detections: {:?}",
            report.detections
        );
        assert_eq!(report.score.missed, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replay_can_be_fed_in_one_push() {
        let dir = scratch("push");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let report = run(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: None,
                speed: 1.0,
                mix: Vec::new(),
            },
        )
        .unwrap();
        // One push judges only the state at the end of the recording: the
        // last instance is locked there, the first one is not observed.
        assert!(report.observations > 0);
        assert!(!report.detections.is_empty());
        assert!(report.score.matched < report.score.truths);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replay_keeps_the_raw_channels_apart() {
        let dir = scratch("stereo");
        write_fixture(&dir, 2, 2.0).unwrap();
        let stereo = stereo_copy(&dir);
        let labels = fixture_labels(&dir);
        let report = run(
            &dir,
            "zh-Hans",
            &stereo,
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: Some(0.25),
                speed: 1.0,
                mix: Vec::new(),
            },
        )
        .unwrap();
        // The stereo copy carries the fixture on both raw channels; the
        // downmix is the mono mix, so the replay finds the same two lines.
        assert_eq!(report.score.matched, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_replay_scores_the_same_instances() {
        let dir = scratch("live");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let report = run(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Realtime,
                interval: Some(0.25),
                speed: 0.0,
                mix: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(report.pace, Pace::Realtime);
        assert_eq!(report.score.matched, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Views of `frames` frames that all carry the same sample.
    fn flat_views(rate: u32, frames: usize, value: f32) -> WavViews {
        WavViews {
            rate,
            frames,
            channels: vec![vec![value; frames]],
            mid: vec![value; frames],
        }
    }

    /// A mixed recording that plays on the police line.
    fn mixed_line(offset: f64, seconds: f64) -> Mixed {
        Mixed {
            path: PathBuf::from("other.wav"),
            channel: Channel::Police,
            offset,
            gain: 1.0,
            lane: DEFAULT_MIX_LANE.into(),
            views: flat_views(8_000, (seconds * 8_000.0) as usize, 0.5),
        }
    }
    /// A labelled instance on a lane.
    fn truth(lane: &str, audio_id: &str, start: f64, end: f64) -> Truth {
        Truth {
            channel: "radio".into(),
            lane: lane.into(),
            audio_id: audio_id.into(),
            occurrence: 1,
            start,
            end,
            reference: 0.0,
            aliases: Vec::new(),
            allow_prediction: true,
            negative: false,
        }
    }

    /// The raw samples of one of the fixture's lines, written on their own.
    ///
    /// The samples are the ones the fixture was built from, so the matcher
    /// knows the recording.
    fn line_wav(dir: &Path, count: usize, seconds: f64, index: usize) -> PathBuf {
        let (_, recordings, _) = synthesize(count, seconds, 44_100);
        let path = dir.join(format!("line-{index}.wav"));
        write_pcm16(&path, 44_100, &recordings[index].samples).unwrap();
        path
    }

    /// A silent recording, so the only sound on the channel is the mix.
    fn silence(dir: &Path, seconds: f64) -> PathBuf {
        let path = dir.join("silence.wav");
        let frames = (seconds * 48_000.0).round() as usize;
        write_pcm16(&path, 48_000, &vec![0.0; frames]).unwrap();
        path
    }

    /// A label file with the same recording on both lanes of one channel.
    fn two_lane_labels() -> MultiLabels {
        MultiLabels::read(
            r#"{
                "coverage": "full",
                "instances": [
                    {"channel": "radio", "lane": "main", "audio_id": "fixture-00",
                     "start": 0.0, "end": 2.2, "reference": 0.0},
                    {"channel": "radio", "lane": "second", "audio_id": "fixture-00",
                     "start": 0.0, "end": 2.2, "reference": 0.0}
                ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn a_mix_without_a_channel_is_folded_into_the_police_line() {
        assert_eq!(DEFAULT_MIX_CHANNEL, "police");
        assert_eq!(DEFAULT_MIX_LANE, SECOND_LANE);
        let mix = Mix {
            path: PathBuf::from("other.wav"),
            offset: 0.0,
            gain: 1.0,
            channel: None,
            lane: None,
        };
        assert_eq!(mix.channel().unwrap(), Channel::Police);
        assert_eq!(mix.lane(), DEFAULT_MIX_LANE);
        // A named channel is used as it is.
        let mix = Mix {
            channel: Some("npc".into()),
            ..mix
        };
        assert_eq!(mix.channel().unwrap(), Channel::Npc);
        // An unknown channel is refused.
        let mix = Mix {
            channel: Some("tv".into()),
            ..mix
        };
        assert!(mix.channel().is_err());
    }

    #[test]
    fn a_mixed_recording_is_folded_into_the_channel_it_names() {
        // One second of recording at eight thousand samples a second.
        let base = flat_views(8_000, 8_000, 1.0);
        let audio = channel_views(&base, &[mixed_line(0.25, 0.25)]);
        let police = audio
            .iter()
            .find(|(channel, _)| *channel == Channel::Police)
            .unwrap();
        let radio = audio
            .iter()
            .find(|(channel, _)| *channel == Channel::Radio)
            .unwrap();
        // The mixed recording starts a quarter of a second in: two thousand
        // frames of eight thousand samples a second, and runs a quarter of a
        // second.
        assert_eq!(police.1.mid[0], 1.0);
        assert_eq!(police.1.mid[1_999], 1.0);
        assert_eq!(police.1.mid[2_000], 1.5);
        assert_eq!(police.1.mid[3_999], 1.5);
        assert_eq!(police.1.mid[4_000], 1.0);
        // The other channels keep the recording as it is.
        assert_eq!(radio.1.mid, base.mid);
        assert_eq!(radio.1.frames, base.frames);
    }

    #[test]
    fn a_mixed_recording_is_heard_on_its_own_lane_while_it_plays() {
        let mixes = [mixed_line(1.0, 1.0)];
        // While the mixed recording plays, what is heard on that channel is
        // the second lane.
        assert_eq!(lane_at(&mixes, Channel::Police, 1.0), DEFAULT_MIX_LANE);
        assert_eq!(lane_at(&mixes, Channel::Police, 1.99), DEFAULT_MIX_LANE);
        // Before and after it, the channel is back to its own recording.
        assert_eq!(lane_at(&mixes, Channel::Police, 0.99), MAIN_LANE);
        assert_eq!(lane_at(&mixes, Channel::Police, 2.0), MAIN_LANE);
        // Another channel is not touched by the mix.
        assert_eq!(lane_at(&mixes, Channel::Radio, 1.5), MAIN_LANE);
    }

    #[test]
    fn a_detection_does_not_satisfy_an_instance_of_another_lane() {
        let instances = vec![truth("main", "a", 0.0, 2.0), truth("second", "b", 0.0, 2.0)];
        // An answer on the main lane naming the recording of the second lane.
        let detection = Detection::new("radio", "main", "b", 1.0, 1.0);
        let score = score_truths(&instances, &[detection], Coverage::Full);
        // The second-lane instance stays missed: the answer belongs to the
        // other lane.
        assert!(!score.instances[1].matched);
        assert_eq!(score.matched, 0);
        assert_eq!(score.missed, 2);
        // It is judged against the instance on its own lane, where the name
        // is wrong.
        assert_eq!(score.correct, 0);
        assert_eq!(score.wrong_id, 1);
        // The other way round: a second-lane answer naming the recording of
        // the main lane leaves the main instance missed.
        let detection = Detection::new("radio", "second", "a", 1.0, 1.0);
        let score = score_truths(&instances, &[detection], Coverage::Full);
        assert!(!score.instances[0].matched);
        assert_eq!(score.matched, 0);
        assert_eq!(score.missed, 2);
        assert_eq!(score.wrong_id, 1);
    }

    #[test]
    fn one_detection_satisfies_one_instance_at_most() {
        let instances = vec![truth("main", "a", 0.0, 2.0), truth("main", "a", 0.5, 2.5)];
        let detection = Detection::new("radio", "main", "a", 1.0, 1.0);
        let score = score_truths(&instances, &[detection], Coverage::Full);
        // The answer fits both instances, but it only ever satisfies one.
        assert_eq!(score.correct, 1);
        assert_eq!(score.matched, 1);
        assert_eq!(score.missed, 1);
        assert!(score.instances[0].matched);
        assert!(!score.instances[1].matched);
    }

    #[test]
    fn the_same_recording_twice_is_matched_by_its_own_occurrence() {
        let mut first = truth("main", "a", 0.0, 2.0);
        first.occurrence = 1;
        let mut second = truth("main", "a", 4.0, 6.0);
        second.occurrence = 2;
        let detections = vec![
            Detection::new("radio", "main", "a", 1.0, 1.0),
            Detection::new("radio", "main", "a", 1.0, 5.0),
        ];
        let score = score_truths(&[first, second], &detections, Coverage::Full);
        assert_eq!(score.matched, 2);
        assert_eq!(score.missed, 0);
        assert_eq!(score.instances[0].occurrence, 1);
        assert_eq!(score.instances[1].occurrence, 2);
        assert_eq!(score.instances[0].matched_at, Some(1.0));
        assert_eq!(score.instances[1].matched_at, Some(5.0));
    }

    #[test]
    fn a_mixed_recording_is_heard_on_the_second_lane_of_its_channel() {
        let dir = scratch("mix");
        write_fixture(&dir, 1, 2.0).unwrap();
        let line = line_wav(&dir, 1, 2.0, 0);
        let recording = silence(&dir, 2.5);
        let labels = two_lane_labels();
        let report = run(
            &dir,
            "zh-Hans",
            &recording,
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: Some(0.25),
                speed: 1.0,
                mix: vec![Mix {
                    path: line,
                    offset: 0.0,
                    gain: 1.0,
                    channel: Some("radio".into()),
                    lane: None,
                }],
            },
        )
        .unwrap();
        // The mix is reported back with the channel and the lane it was put on.
        assert_eq!(report.mixes.len(), 1);
        assert_eq!(report.mixes[0].channel, "radio");
        assert_eq!(report.mixes[0].lane, DEFAULT_MIX_LANE);
        assert_eq!(report.mixes[0].offset, 0.0);
        assert_eq!(report.mixes[0].gain, 1.0);
        assert!((report.mixes[0].seconds - 2.0).abs() < 0.05, "{report:?}");
        // The channel was opened and heard.
        assert!(report
            .channels
            .iter()
            .any(|channel| channel.channel == "radio" && channel.opened));
        assert!(report.observations > 0);
        // The line that was mixed in is heard, on the second lane.
        let heard: Vec<&Detection> = report
            .detections
            .iter()
            .filter(|detection| detection.audio_id == "fixture-00")
            .collect();
        assert!(!heard.is_empty(), "detections: {:?}", report.detections);
        assert!(
            heard
                .iter()
                .all(|detection| detection.lane == DEFAULT_MIX_LANE),
            "detections: {:?}",
            report.detections
        );
        // The answer belongs to the second lane only: the main-lane instance
        // of the very same recording stays missed.
        assert_eq!(report.score.truths, 2);
        assert_eq!(report.score.matched, 1);
        assert_eq!(report.score.missed, 1);
        assert!(report.score.instances[1].matched);
        assert!(!report.score.instances[0].matched);
        assert_eq!(report.score.detections, report.detections.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mixed_recording_is_folded_in_whatever_the_pace_is() {
        let dir = scratch("mix-push");
        write_fixture(&dir, 1, 2.0).unwrap();
        let line = line_wav(&dir, 1, 2.0, 0);
        let recording = silence(&dir, 2.5);
        let labels = two_lane_labels();
        let report = run(
            &dir,
            "zh-Hans",
            &recording,
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: None,
                speed: 1.0,
                mix: vec![Mix {
                    path: line,
                    offset: 0.0,
                    gain: 1.0,
                    channel: Some("radio".into()),
                    lane: None,
                }],
            },
        )
        .unwrap();
        // The whole segment is handed over in one push: the mix is still
        // folded in and the matcher still hears the line.
        assert_eq!(report.mixes.len(), 1);
        assert!(report.observations > 0);
        assert!(
            !report.detections.is_empty(),
            "detections: {:?}",
            report.detections
        );
        assert_eq!(report.score.detections, report.detections.len() as u64);
        assert_eq!(report.score.truths, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_replay_with_a_mix_keeps_the_wall_clock_with_the_audio() {
        let dir = scratch("live-mix");
        write_fixture(&dir, 1, 0.3).unwrap();
        let line = line_wav(&dir, 1, 0.3, 0);
        let recording = silence(&dir, 0.3);
        let labels = MultiLabels::read(r#"{"instances":[]}"#).unwrap();
        let plan = |speed| Plan {
            pace: Pace::Realtime,
            interval: Some(0.25),
            speed,
            mix: vec![Mix {
                path: line.clone(),
                offset: 0.0,
                gain: 1.0,
                channel: Some("radio".into()),
                lane: None,
            }],
        };
        let live = run(&dir, "zh-Hans", &recording, &labels, plan(1.0)).unwrap();
        assert_eq!(live.pace, Pace::Realtime);
        assert_eq!(live.mixes.len(), 1);
        assert_eq!(live.mixes[0].lane, DEFAULT_MIX_LANE);
        assert_eq!(live.mixes[0].channel, "radio");
        assert!(live.observations > 0);
        assert!((live.audio_seconds - 0.3).abs() < 0.01, "{live:?}");
        // The wall clock followed the audio clock: the replay did not finish
        // before the recording had played.
        assert!(
            live.wall_seconds >= live.audio_seconds * 0.5,
            "wall {} for {} seconds of audio",
            live.wall_seconds,
            live.audio_seconds
        );
        // A faster pace does not wait for the whole recording.
        let fast = run(&dir, "zh-Hans", &recording, &labels, plan(4.0)).unwrap();
        assert!(
            fast.wall_seconds >= live.audio_seconds / 4.0 * 0.5,
            "wall {} for {} seconds of audio",
            fast.wall_seconds,
            live.audio_seconds
        );
        assert!(
            fast.wall_seconds < live.audio_seconds,
            "wall {} for {} seconds of audio",
            fast.wall_seconds,
            live.audio_seconds
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replay_without_any_resource_reports_the_channels_it_could_not_open() {
        let dir = scratch("empty");
        let recording = silence(&dir, 1.0);
        let labels = MultiLabels::read(r#"{"instances":[]}"#).unwrap();
        let report = run(&dir, "zh-Hans", &recording, &labels, Plan::default()).unwrap();
        // Nothing could be played, but the report says which channel failed
        // and why, instead of falling over.
        assert_eq!(report.observations, 0);
        assert!(report.detections.is_empty());
        assert_eq!(report.channels.len(), 4);
        assert!(report.channels.iter().all(|channel| !channel.opened));
        assert!(report
            .channels
            .iter()
            .all(|channel| channel.error.is_some()));
        assert_eq!(report.score.detections, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
