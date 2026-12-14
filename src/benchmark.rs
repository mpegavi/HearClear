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
        wav::Wav,
        Result,
    };
    use serde::Serialize;
    use std::path::Path;

    /// The slice length a replay uses when the caller does not say.
    pub const DEFAULT_INTERVAL: f64 = 0.5;

    /// How a recording is fed to the matcher.
    #[derive(Clone, Copy, Debug)]
    pub struct Plan {
        /// The rhythm: a live feed or a fast replay.
        pub pace: Pace,
        /// The slice length in seconds. `None` hands the whole segment over
        /// in one push.
        pub interval: Option<f64>,
        /// How fast the wall clock runs against the audio in the live pace.
        /// `0.0` does not wait at all.
        pub speed: f64,
    }

    impl Default for Plan {
        fn default() -> Self {
            Self {
                pace: Pace::Offline,
                interval: Some(DEFAULT_INTERVAL),
                speed: 1.0,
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

    /// Everything a replay produced.
    #[derive(Clone, Debug, Serialize)]
    pub struct Replay {
        pub pace: Pace,
        pub interval: Option<f64>,
        pub audio_seconds: f64,
        /// Wall-clock seconds the replay took.
        pub wall_seconds: f64,
        /// How many observations were taken over the channels.
        pub observations: u64,
        pub channels: Vec<ChannelReport>,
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
        let views = wav_views.views();
        let rate = wav.rate;

        let mut streams: Vec<(Channel, Stream)> = Vec::new();
        let mut reports: Vec<ChannelReport> = Vec::new();
        for channel in Channel::ALL {
            match Radio::open_channel(root, language, channel).and_then(|radio| radio.stream(rate))
            {
                Ok(stream) => {
                    reports.push(ChannelReport {
                        channel: channel.id().to_string(),
                        opened: true,
                        error: None,
                    });
                    streams.push((channel, stream));
                }
                Err(error) => reports.push(ChannelReport {
                    channel: channel.id().to_string(),
                    opened: false,
                    error: Some(error.to_string()),
                }),
            }
        }
        if streams.is_empty() {
            return Err(format!("No channel could be opened in {}", root.display()).into());
        }

        let started = std::time::Instant::now();
        let mut detections: Vec<Detection> = Vec::new();
        let mut observations = 0u64;
        match plan.interval {
            // The whole segment in one push: the matcher jumps ahead to the
            // best anchor, and only the state at the end is judged.
            None => {
                let end = frames as f64 / f64::from(rate);
                push(&mut streams, &views, 0, frames, end)?;
                observations += observe(&mut streams, end, &mut detections);
            }
            // The same segment, cut into slices, so the whole timeline can be
            // judged. In the live pace the wall clock is kept in step with it.
            Some(interval) => {
                let step = ((interval * f64::from(rate)).round() as usize).max(1);
                let mut offset = 0usize;
                let mut time = 0.0f64;
                while offset < frames {
                    let take = step.min(frames - offset);
                    let end = time + take as f64 / f64::from(rate);
                    push(&mut streams, &views, offset, take, end)?;
                    offset += take;
                    time = end;
                    observations += observe(&mut streams, time, &mut detections);
                    if plan.pace == Pace::Realtime && plan.speed > 0.0 {
                        let target = time / plan.speed;
                        let elapsed = started.elapsed().as_secs_f64();
                        if target > elapsed {
                            std::thread::sleep(std::time::Duration::from_secs_f64(
                                target - elapsed,
                            ));
                        }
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
            detections,
            score,
        })
    }

    /// Hand one slice of the recording to every channel.
    fn push(
        streams: &mut [(Channel, Stream)],
        views: &[&[f32]],
        offset: usize,
        take: usize,
        end: f64,
    ) -> Result<()> {
        let chunk: Vec<&[f32]> = views
            .iter()
            .map(|view| &view[offset..offset + take])
            .collect();
        for (_, stream) in streams.iter_mut() {
            stream.push_views(&chunk, end)?;
        }
        Ok(())
    }

    /// Take what the matcher believes right now, on every channel.
    fn observe(
        streams: &mut [(Channel, Stream)],
        time: f64,
        detections: &mut Vec<Detection>,
    ) -> u64 {
        let mut count = 0;
        for (channel, stream) in streams.iter_mut() {
            let name = channel.id().to_string();
            if let Some((audio_id, position)) = stream.locked(time) {
                detections.push(Detection {
                    channel: name.clone(),
                    lane: MAIN_LANE.to_string(),
                    audio_id,
                    position,
                    time,
                    predicted: false,
                });
                count += 1;
            }
            if let Some((audio_id, position)) = stream.partner_locked(time) {
                detections.push(Detection {
                    channel: name.clone(),
                    lane: SECOND_LANE.to_string(),
                    audio_id,
                    position,
                    time,
                    predicted: false,
                });
                count += 1;
            }
            // A bridge answer is a guess, not a confirmation. It is reported
            // as a detection so the label file can say whether a guess may
            // count for an instance.
            if let Some(caption) = stream.caption(time) {
                if caption.predicted {
                    detections.push(Detection {
                        channel: name.clone(),
                        lane: MAIN_LANE.to_string(),
                        audio_id: caption.audio_id,
                        position: caption.cue.start,
                        time,
                        predicted: true,
                    });
                    count += 1;
                }
            }
        }
        count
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
    use super::replay::{replay, Plan};
    use super::*;
    use crate::builder::write_fixture;
    use crate::wav::{write_pcm16_stereo, Wav};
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
        let report = replay(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: Some(0.25),
                speed: 1.0,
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
        let report = replay(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: None,
                speed: 1.0,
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
        let report = replay(
            &dir,
            "zh-Hans",
            &stereo,
            &labels,
            Plan {
                pace: Pace::Offline,
                interval: Some(0.25),
                speed: 1.0,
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
        let report = replay(
            &dir,
            "zh-Hans",
            &dir.join("fixture.wav"),
            &labels,
            Plan {
                pace: Pace::Realtime,
                interval: Some(0.25),
                speed: 0.0,
            },
        )
        .unwrap();
        assert_eq!(report.pace, Pace::Realtime);
        assert_eq!(report.score.matched, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
