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
    /// Repeat confirmations of an instance that already had its answer.
    /// They are kept apart so repeated verification is not a new hit.
    pub duplicate_publish: u64,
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
                } else if results[index].matched {
                    // The same occurrence confirmed again is not a new hit.
                    score.duplicate_publish += 1;
                } else {
                    score.correct += 1;
                    if detection.predicted {
                        score.correct_predicted += 1;
                    }
                    let result = &mut results[index];
                    result.matched = true;
                    score.matched += 1;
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
/// The diagnostics the matcher prints, read back as numbers.
///
/// The matcher says what it did as one line of `key value` pairs, and the
/// numbers in that line are what the schedule artefacts are made of. The
/// line is machine-written and its shape is fixed, so it is parsed here
/// instead of being re-derived at every call site.
pub mod diagnostics {
    use serde::Serialize;
    use std::collections::BTreeMap;

    /// One diagnostic line, with the numbers taken out of it.
    #[derive(Clone, Debug, Default, Serialize)]
    pub struct Line {
        /// The counters the line carries.
        pub counters: BTreeMap<String, u64>,
        /// The free-text samples the line carries.
        pub samples: BTreeMap<String, String>,
    }

    impl Line {
        /// A counter, or zero when the line does not carry it.
        pub fn counter(&self, key: &str) -> u64 {
            self.counters.get(key).copied().unwrap_or(0)
        }

        /// A sample, when the line carries it.
        pub fn sample(&self, key: &str) -> Option<&str> {
            self.samples.get(key).map(String::as_str)
        }

        /// The sum of several counters.
        pub fn total(&self, keys: &[&str]) -> u64 {
            keys.iter().map(|key| self.counter(key)).sum()
        }
    }

    /// The part of the line a counter belongs to.
    ///
    /// The same word means different things in different parts of the line:
    /// `max` is the probe time in the common part and the reference time in
    /// the police part, so the counters are read part by part.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        /// The part every channel carries.
        Common,
        /// The part only the police channel carries.
        Police,
        /// The part that counts the NPC predictions.
        NpcPredicted,
        /// The part that counts what the NPC gate did.
        NpcGate,
    }

    /// The counters of the part every channel carries.
    const COMMON: &[(&str, &str)] = &[
        ("windows", "windows"),
        ("queries", "queries"),
        ("below_votes", "below_votes"),
        ("no_candidate", "no_candidate"),
        ("matched", "matched"),
        ("probe_ms last", "probe_ms_last"),
        ("max", "probe_ms_max"),
        ("trimmed", "trimmed"),
        ("query", "query_hashes"),
        ("anchors", "anchors"),
        ("led", "led"),
        ("rej_fresh", "rej_fresh"),
        ("rej_span", "rej_span"),
        ("view_missing", "view_missing"),
        ("weak", "weak"),
        ("consensus", "consensus"),
        ("witness", "witness"),
        ("confirmed", "confirmed"),
    ];

    /// The counters of the part only the police channel carries.
    const POLICE: &[(&str, &str)] = &[
        ("no_verify", "no_verify"),
        ("no_waveform", "no_waveform"),
        ("no_spectrum", "no_spectrum"),
        ("over_budget", "over_budget"),
        ("confirm_failed", "confirm_failed"),
        ("seq live", "seq_live"),
        ("props", "seq_props"),
        ("confirmed", "seq_confirmed"),
        ("continued", "seq_continued"),
        ("used", "seq_used"),
        ("hits", "seq_hits"),
        ("residual req", "residual_requested"),
        ("nom", "residual_nominated"),
        ("ver", "residual_verified"),
        ("rej", "residual_rejected"),
        ("pub", "residual_published"),
        ("att", "residual_attempted"),
        ("sup", "residual_suppressed"),
        ("thr", "residual_throttled"),
        ("que", "residual_queued"),
        ("exp", "residual_expired"),
        ("ref_ms last", "ref_ms_last"),
        ("max", "ref_ms_max"),
    ];

    /// The counters that count the NPC predictions.
    const NPC_PREDICTED: &[(&str, &str)] = &[
        ("gen", "npc_predicted_generated"),
        ("shown", "npc_predicted_shown"),
        ("corrected", "npc_predicted_corrected"),
        ("challenge", "npc_challenges"),
        ("event", "npc_challenge_events"),
        ("display_suppressed", "npc_predicted_display_suppressed"),
    ];

    /// The counters that count what the NPC gate did.
    const NPC_GATE: &[(&str, &str)] = &[
        ("nom", "npc_nominated"),
        ("rej_fresh", "npc_reject_fresh"),
        ("rej_span", "npc_reject_span"),
        ("rej_hashes", "npc_reject_hashes"),
        ("rej_ends", "npc_reject_ends"),
        ("rej_cov", "npc_reject_coverage"),
        ("rej_age", "npc_reject_age"),
        ("rej_vol", "npc_reject_volume"),
        ("rej_votes", "npc_reject_votes"),
        ("rej_text", "npc_reject_text_consensus"),
        ("rescue elig", "npc_rescue_eligible"),
        ("att", "npc_rescue_attempted"),
        ("miss_ref", "npc_rescue_missing_reference"),
        ("decoy", "npc_rescue_decoy"),
        ("align", "npc_rescue_alignment"),
        ("age", "npc_rescue_age"),
        ("view", "npc_rescue_view_conflict"),
        ("ok", "npc_rescue_accepted"),
        ("regular", "npc_accepted_regular"),
        ("disp", "npc_displayed"),
        ("dsup", "npc_display_suppressed"),
        ("exp", "npc_expired"),
    ];

    /// The markers a sample starts with.
    const SAMPLE_MARKERS: &[(&str, &str)] = &[
        ("last confirm", "last_confirm"),
        ("last seq", "last_seq"),
        ("last residual", "last_residual"),
        ("last rescue", "last_rescue"),
        ("last npc", "last_npc"),
    ];

    /// The words a sample ends at.
    const SAMPLE_STOPS: &[&str] = &[
        " last seq ",
        " last residual ",
        " last rescue ",
        " last npc ",
        " last ",
        " song ",
        " mode ",
        " session nominated ",
        " cache ",
    ];

    /// Read one diagnostic line.
    pub fn parse(text: &str) -> Line {
        let (counters_text, samples) = split_samples(text);
        let mut line = Line {
            counters: BTreeMap::new(),
            samples: samples
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
        };
        let tokens: Vec<&str> = counters_text.split_whitespace().collect();
        let mut section = Section::Common;
        let mut index = 0;
        while index < tokens.len() {
            let token = tokens[index];
            // The police line repeats the common counters inside `police=`,
            // with the first common counter glued to the `=` (`police=windows`).
            // They were read already, so the repeat is skipped.
            if token == "police=" || token.starts_with("police=") {
                section = Section::Police;
                index += 1;
                if let Some(offset) = tokens[index..]
                    .iter()
                    .position(|word| *word == "view_missing")
                {
                    index += offset + 2;
                }
                continue;
            }
            if token == "npc" && matches(&tokens, index + 1, "predicted") {
                section = Section::NpcPredicted;
                index += 2;
                continue;
            }
            if token == "npc_gate" {
                section = Section::NpcGate;
                index += 1;
                continue;
            }
            // "best (track 7 with 3 votes)"
            if token == "best" {
                if index + 5 < tokens.len()
                    && tokens[index + 1] == "(track"
                    && tokens[index + 3] == "with"
                    && tokens[index + 5] == "votes)"
                {
                    line.counters
                        .insert("best_track".into(), number(tokens[index + 2]).unwrap_or(0));
                    line.counters
                        .insert("best_votes".into(), number(tokens[index + 4]).unwrap_or(0));
                    index += 6;
                    continue;
                }
                index += 1;
                continue;
            }
            // "top 3 votes (track 7)"
            if token == "top" {
                if let Some(value) = tokens.get(index + 1).and_then(|token| number(token)) {
                    line.counters.insert("top_votes".into(), value);
                    let mut next = index + 2;
                    if tokens.get(next) == Some(&"votes") {
                        next += 1;
                    }
                    if tokens.get(next) == Some(&"(track") {
                        if let Some(track) = tokens.get(next + 1).and_then(|token| number(token)) {
                            line.counters.insert("top_track".into(), track);
                        }
                        next += 2;
                    }
                    index = next;
                    continue;
                }
                index += 1;
                continue;
            }
            match key_at(section, &tokens, index) {
                Some((name, words)) => {
                    match tokens.get(index + words).and_then(|token| number(token)) {
                        Some(value) => {
                            line.counters.insert(name.to_string(), value);
                            index += words + 1;
                        }
                        // The key is there but its value is not a number:
                        // the key is skipped and the line goes on.
                        None => index += words,
                    }
                }
                None => index += 1,
            }
        }
        line
    }

    /// The counter that starts at a token, if any.
    ///
    /// The longest key wins: `npc_gate rescue elig` is looked for before
    /// `npc_gate rescue`.
    fn key_at(section: Section, tokens: &[&str], index: usize) -> Option<(&'static str, usize)> {
        let table = match section {
            Section::Common => COMMON,
            Section::Police => POLICE,
            Section::NpcPredicted => NPC_PREDICTED,
            Section::NpcGate => NPC_GATE,
        };
        let mut best: Option<(&'static str, usize)> = None;
        for (key, name) in table {
            let words = key.split(' ').count();
            if best.is_some_and(|(_, length)| words <= length) {
                continue;
            }
            if matches(tokens, index, key) {
                best = Some((name, words));
            }
        }
        best
    }

    /// Whether the tokens at a place are a key.
    fn matches(tokens: &[&str], index: usize, key: &str) -> bool {
        let mut position = index;
        for word in key.split(' ') {
            if tokens.get(position) != Some(&word) {
                return false;
            }
            position += 1;
        }
        true
    }

    /// The number a token starts with.
    fn number(token: &str) -> Option<u64> {
        let digits: String = token
            .chars()
            .take_while(|digit| digit.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            None
        } else {
            digits.parse().ok()
        }
    }

    /// Take the samples out of a diagnostic line.
    ///
    /// The samples are free text, so they are cut out by their markers. The
    /// counters are then read from what is left: a word inside a sample can
    /// no longer be taken for a counter.
    fn split_samples(text: &str) -> (String, Vec<(&'static str, String)>) {
        let mut samples = Vec::new();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (marker, name) in SAMPLE_MARKERS {
            let Some(position) = text.find(marker) else {
                continue;
            };
            let start = position + marker.len();
            let end = next_stop(text, start);
            samples.push((*name, text[start..end].trim().to_string()));
            spans.push((position, end));
        }
        // The sample at the end of the line, the one without a name of its own.
        if let Some(position) = text.rfind(" last ") {
            let start = position + " last ".len();
            let end = next_stop(text, start);
            if !spans
                .iter()
                .any(|(from, to)| position >= *from && position < *to)
            {
                samples.push(("last", text[start..end].trim().to_string()));
                spans.push((position, end));
            }
        }
        let mut out = String::new();
        let mut cursor = 0;
        for (start, end) in spans {
            if start < cursor {
                continue;
            }
            out.push_str(&text[cursor..start]);
            out.push(' ');
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        (out, samples)
    }

    /// Where a sample ends: at the next marker, or at the end of the line.
    fn next_stop(text: &str, start: usize) -> usize {
        let mut end = text.len();
        for stop in SAMPLE_STOPS {
            if let Some(position) = text[start..].find(stop) {
                end = end.min(start + position);
            }
        }
        end
    }
}

pub mod replay {
    use super::{
        diagnostics, score_truths, Detection, MultiLabels, MultiScore, Pace, MAIN_LANE, SECOND_LANE,
    };
    use crate::{
        radio::{Channel, Radio, Stream},
        settings::NpcMode,
        wav::{Wav, WavViews},
        Result,
    };
    use serde::{Deserialize, Serialize};
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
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

    /// How many slices may wait for a channel in the concurrent pace when
    /// the caller does not say.
    ///
    /// The queue is the capture queue of a channel: it holds the slices that
    /// were handed over but not dealt with yet.
    pub const DEFAULT_QUEUE_DEPTH: usize = 8;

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
    pub fn channel_views(base: &WavViews, mixes: &[Mixed]) -> Vec<(Channel, Arc<WavViews>)> {
        let shared = Arc::new(base.clone());
        let mut views: Vec<(Channel, Arc<WavViews>)> = Channel::ALL
            .iter()
            .map(|channel| (*channel, Arc::clone(&shared)))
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
            *audio = Arc::new(own);
        }
        views
    }

    /// How the channels consume the recording.
    ///
    /// The serial pace is the old one: one channel after the other, all on
    /// the same thread. The concurrent pace is the production shape: every
    /// channel consumes the same recording at the same time, each on its own
    /// thread with a bounded queue in front of it.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum Concurrency {
        /// One channel after the other, on one thread.
        #[default]
        Serial,
        /// Every channel at once, each on its own thread.
        Concurrent,
    }

    /// V7-07：回放面对墙钟负载时怎么表现。
    ///
    /// `Deterministic` 关掉按墙钟的过载退让，保证同一输入逐次一致（自动化
    /// 回归的默认）。`Production` 保留真实负载检测、过载退让、节拍与任务
    /// 有效期，只有它能用来验收生产实时策略。两者都不会关闭 TTL 或放宽
    /// 声学/事实准入。
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ReplayPolicy {
        /// Wall-clock-independent: no overload back-off (the default).
        #[default]
        Deterministic,
        /// The live policy: overload feedback, probe pacing and TTL all active.
        Production,
    }

    impl ReplayPolicy {
        pub fn name(self) -> &'static str {
            match self {
                ReplayPolicy::Deterministic => "deterministic",
                ReplayPolicy::Production => "production",
            }
        }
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
        /// How the channels consume the recording.
        pub concurrency: Concurrency,
        /// How many slices may wait for a channel in the concurrent pace.
        pub queue_depth: usize,
        /// How far the NPC channel may go beyond what it recognised.
        pub npc_mode: NpcMode,
        /// Whether the completion mode also runs the extra first-line probe.
        pub npc_completion_startup: bool,
        /// How the replay responds to wall-clock load (V7-07).
        pub replay_policy: ReplayPolicy,
        /// Whether the per-tick diagnostics are collected.
        pub collect_diagnostics: bool,
    }

    impl Default for Plan {
        fn default() -> Self {
            Self {
                pace: Pace::Offline,
                interval: Some(DEFAULT_INTERVAL),
                speed: 1.0,
                mix: Vec::new(),
                concurrency: Concurrency::default(),
                queue_depth: DEFAULT_QUEUE_DEPTH,
                npc_mode: NpcMode::default(),
                npc_completion_startup: false,
                replay_policy: ReplayPolicy::default(),
                collect_diagnostics: false,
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
        /// How loud it is next to the main recording, in decibels.
        ///
        /// `None` when there is no mix to compare it with.
        pub snr_db: Option<f64>,
    }

    /// What one channel did with one slice of the recording.
    #[derive(Clone, Debug, Serialize)]
    pub struct TickRecord {
        /// The channel that handled the slice.
        pub channel: String,
        /// The audio time the slice ended at.
        pub time: f64,
        /// How long the channel spent on the slice, in milliseconds.
        pub decision_ms: f64,
        /// How long the slice was, in seconds.
        pub slice_seconds: f64,
        /// The diagnostic line of the slice, when they were collected.
        pub diagnostics: Option<diagnostics::Line>,
    }

    /// How long one channel spent deciding during a replay.
    #[derive(Clone, Debug, Serialize)]
    pub struct ChannelTiming {
        /// The channel.
        pub channel: String,
        /// How long it spent deciding, in milliseconds.
        pub elapsed_ms: f64,
        /// How many slices it handled.
        pub slices: u64,
    }

    /// Everything a replay produced.
    #[derive(Clone, Debug, Serialize)]
    pub struct Replay {
        pub pace: Pace,
        pub interval: Option<f64>,
        /// The NPC mode the run used.
        pub npc_mode: String,
        /// Whether the completion mode also ran the extra first-line probe.
        pub npc_completion_startup: bool,
        /// The replay policy the run used (V7-07).
        pub replay_policy: String,
        /// How fast the wall clock ran against the audio.
        pub speed: f64,
        /// How the channels consumed the recording.
        pub concurrency: Concurrency,
        /// How many slices could wait for a channel.
        pub queue_depth: usize,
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
        /// What each channel did with each slice.
        pub ticks: Vec<TickRecord>,
        /// How long each channel spent deciding.
        pub channel_ms: Vec<ChannelTiming>,
    }

    /// Feed a recording to the matcher and score what it reported.
    ///
    /// Every channel is fed the same clock, so a line that plays on the radio
    /// and the same line on the partner lane are judged against the same
    /// moment of the recording.
    /// Play a recording through the matcher and say what came out.
    ///
    /// The pace says how the recording is fed and the concurrency says who
    /// eats it: the serial pace hands every slice to one channel after the
    /// other, the concurrent pace hands every slice to every channel at
    /// once, each on its own thread.
    pub fn replay(
        root: &Path,
        language: &str,
        wav_path: &Path,
        labels: &MultiLabels,
        plan: Plan,
    ) -> Result<Replay> {
        let prepared = prepare(root, language, wav_path, labels, &plan)?;
        match plan.concurrency {
            Concurrency::Serial => play_serial(prepared, plan, labels),
            Concurrency::Concurrent => concurrent::play(prepared, plan, labels),
        }
    }

    /// Everything a replay needs before it starts playing.
    pub struct Prepared {
        /// Where the resources are.
        root: PathBuf,
        /// The language of the resources.
        language: String,
        /// The recording, as the matcher wants it.
        views: WavViews,
        /// How many frames it holds.
        frames: usize,
        /// Its sample rate.
        rate: u32,
        /// How long it is, in seconds.
        audio_seconds: f64,
        /// The recordings folded into the channels.
        mixes: Vec<Mixed>,
        /// The audio every channel is fed.
        audio: Vec<(Channel, Arc<WavViews>)>,
    }

    /// Read the recording and the mixes, before anything is played.
    fn prepare(
        root: &Path,
        language: &str,
        wav_path: &Path,
        labels: &MultiLabels,
        plan: &Plan,
    ) -> Result<Prepared> {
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

        Ok(Prepared {
            root: root.to_path_buf(),
            language: language.to_string(),
            views: wav_views,
            frames,
            rate,
            audio_seconds,
            mixes,
            audio,
        })
    }

    /// Play the prepared recording on one thread, one channel after the
    /// other.
    ///
    /// This is the old path, and it is kept as the yardstick: the concurrent
    /// pace is measured against it.
    fn play_serial(prepared: Prepared, plan: Plan, labels: &MultiLabels) -> Result<Replay> {
        let Prepared {
            root,
            language,
            views,
            frames,
            rate,
            audio_seconds,
            mixes,
            audio,
        } = prepared;

        let mut feeds: Vec<Feed> = Vec::new();
        let mut reports: Vec<ChannelReport> = Vec::new();
        for (channel, channel_views) in &audio {
            match Radio::open_channel(&root, &language, *channel)
                .and_then(|radio| radio.stream(rate))
            {
                Ok(mut stream) => {
                    // The NPC channel is told how far it may go: the mode is
                    // set on the stream that does the recognising.
                    if *channel == Channel::Npc {
                        stream.set_npc_mode(plan.npc_mode);
                        stream.set_completion_startup(plan.npc_completion_startup);
                    }
                    stream.set_offline_replay(plan.replay_policy == ReplayPolicy::Deterministic);
                    reports.push(ChannelReport {
                        channel: channel.id().to_string(),
                        opened: true,
                        error: None,
                    });
                    feeds.push(Feed {
                        channel: *channel,
                        stream,
                        views: Arc::clone(channel_views),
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
        let mut collector = Collector::default();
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
                    observe(
                        &mut feeds,
                        &mixes,
                        end,
                        frames as f64 / f64::from(rate),
                        &mut collector,
                        plan.collect_diagnostics,
                    );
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
                        observe(
                            &mut feeds,
                            &mixes,
                            time,
                            take as f64 / f64::from(rate),
                            &mut collector,
                            plan.collect_diagnostics,
                        );
                        wait_for(&started, time, plan.pace, plan.speed);
                    }
                }
            }
        }

        let wall_seconds = started.elapsed().as_secs_f64();
        Ok(assemble(
            &plan,
            audio_seconds,
            &views,
            &mixes,
            reports,
            collector,
            wall_seconds,
            labels,
        ))
    }

    /// What a replay collects while it plays.
    #[derive(Default)]
    struct Collector {
        /// What the matcher reported.
        detections: Vec<Detection>,
        /// What each channel did with each slice.
        ticks: Vec<TickRecord>,
        /// How long each channel spent deciding, in milliseconds.
        elapsed: Vec<(Channel, f64)>,
        /// How many observations were taken: one per channel and tick.
        observations: u64,
        /// Which lane each recording was heard on.
        lanes: LaneState,
    }

    impl Collector {
        /// Add the time a channel spent on a slice.
        fn add_elapsed(&mut self, channel: Channel, ms: f64) {
            match self.elapsed.iter_mut().find(|(other, _)| *other == channel) {
                Some((_, total)) => *total += ms,
                None => self.elapsed.push((channel, ms)),
            }
        }
    }

    /// Put a finished run together.
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        plan: &Plan,
        audio_seconds: f64,
        base: &WavViews,
        mixes: &[Mixed],
        reports: Vec<ChannelReport>,
        collector: Collector,
        wall_seconds: f64,
        labels: &MultiLabels,
    ) -> Replay {
        let Collector {
            detections,
            ticks,
            elapsed,
            observations,
            ..
        } = collector;
        let mut detections = detections;
        // The order of the reports does not depend on the order the channels
        // happened to answer in, so two runs can be compared.
        detections.sort_by(|left, right| {
            left.time
                .partial_cmp(&right.time)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.channel.cmp(&right.channel))
                .then_with(|| left.lane.cmp(&right.lane))
        });
        let score = score_truths(&labels.instances, &detections, labels.coverage);
        let channel_ms = elapsed
            .iter()
            .map(|(channel, ms)| ChannelTiming {
                channel: channel.id().to_string(),
                elapsed_ms: *ms,
                slices: ticks
                    .iter()
                    .filter(|tick| tick.channel == channel.id())
                    .count() as u64,
            })
            .collect();
        Replay {
            pace: plan.pace,
            interval: plan.interval,
            npc_mode: match plan.npc_mode {
                NpcMode::Completion => "completion".to_string(),
                NpcMode::Precision => "precision".to_string(),
            },
            npc_completion_startup: plan.npc_completion_startup,
            replay_policy: plan.replay_policy.name().to_string(),
            speed: plan.speed,
            concurrency: plan.concurrency,
            queue_depth: plan.queue_depth,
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
                    snr_db: mix_snr_db(base, mix),
                })
                .collect(),
            detections,
            score,
            ticks,
            channel_ms,
        }
    }

    /// How loud a mixed-in recording is next to the main one, in decibels.
    ///
    /// This is the level of the interference against the recording it is
    /// played over: the higher the number, the harder the mix is to hear.
    fn mix_snr_db(base: &WavViews, mix: &Mixed) -> Option<f64> {
        let rate = f64::from(base.rate);
        let start = mix.offset.max(0.0);
        let from = ((start * rate).round() as usize).min(base.mid.len());
        let to = (((start + mix.seconds()) * rate).round() as usize).min(base.mid.len());
        if to <= from {
            return None;
        }
        let main = rms(&base.mid[from..to]);
        let mixed = rms(&mix.views.mid) * mix.gain;
        if main <= 0.0 || mixed <= 0.0 {
            return None;
        }
        Some(20.0 * (main / mixed).log10())
    }

    /// The level of a piece of audio.
    fn rms(samples: &[f32]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum();
        (sum / samples.len() as f64).sqrt()
    }

    /// One channel of a replay: the matcher and the audio it is fed.
    struct Feed {
        /// The channel the matcher listens on.
        channel: Channel,
        /// The matcher itself.
        stream: Stream,
        /// The audio this channel is fed: the downmix first, then the raw
        /// channels.
        views: Arc<WavViews>,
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
    /// One observation is taken per channel and tick, whether or not the
    /// channel had something to say. The time the matcher spent on the tick
    /// is kept, and the diagnostics of the tick are read when they are
    /// wanted: they say what the matcher did with the slice.
    fn observe(
        feeds: &mut [Feed],
        mixes: &[Mixed],
        time: f64,
        slice_seconds: f64,
        collector: &mut Collector,
        collect: bool,
    ) {
        for feed in feeds.iter_mut() {
            let name = feed.channel.id().to_string();
            let started = Instant::now();
            collector.observations += 1;
            if let Some((audio_id, position)) = feed.stream.locked(time) {
                let lane = lane_for(mixes, &collector.lanes, feed.channel, &audio_id, time);
                // A recording that is heard for the first time while a mix is
                // playing is the one the mix carried.
                if let Some(mix) = mix_at(mixes, feed.channel, time) {
                    if !collector.lanes.seen(feed.channel, &audio_id) {
                        collector
                            .lanes
                            .note_mixed(feed.channel, &mix.lane, &audio_id);
                    }
                }
                collector.lanes.remember(feed.channel, &audio_id);
                collector.detections.push(Detection {
                    channel: name.clone(),
                    lane,
                    audio_id,
                    position,
                    time,
                    predicted: false,
                });
            }
            if let Some((audio_id, position)) = feed.stream.partner_locked(time) {
                collector.detections.push(Detection {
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
                    let lane = lane_for(
                        mixes,
                        &collector.lanes,
                        feed.channel,
                        &caption.audio_id,
                        time,
                    );
                    collector.detections.push(Detection {
                        channel: name.clone(),
                        lane,
                        audio_id: caption.audio_id,
                        position: caption.cue.start,
                        time,
                        predicted: true,
                    });
                }
            }
            let decision_ms = started.elapsed().as_secs_f64() * 1000.0;
            collector.add_elapsed(feed.channel, decision_ms);
            // The diagnostics say what the matcher did with this slice.
            let diagnostics = if collect {
                Some(diagnostics::parse(&feed.stream.take_diagnostics()))
            } else {
                None
            };
            collector.ticks.push(TickRecord {
                channel: name,
                time,
                decision_ms,
                slice_seconds,
                diagnostics,
            });
        }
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

    /// The production-shaped replay: every channel consumes the same
    /// recording at the same time.
    ///
    /// The serial path hands one slice to every channel in turn, so a slow
    /// channel holds the others up and the channels never compete for the
    /// machine. In production the capture layer feeds every channel at once
    /// and each channel runs on its own thread: a channel that falls behind
    /// fills its capture queue, and the capture waits for it.
    ///
    /// This replay does the same thing. Every channel gets its own thread and
    /// its own bounded queue of slices, the producer hands each slice to every
    /// channel, and a channel that cannot keep up fills its queue and holds
    /// the producer up instead of the slices being dropped. The matcher of a
    /// channel is opened inside its own thread, so the resources it holds are
    /// never moved between threads.
    pub mod concurrent {
        use super::{
            lane_for, mix_at, ChannelReport, Collector, LaneState, Mixed, Plan, Prepared, Replay,
            ReplayPolicy, TickRecord,
        };
        use crate::{
            radio::{Channel, Radio},
            settings::NpcMode,
            wav::WavViews,
            Result,
        };
        use std::{
            path::Path,
            sync::{mpsc, Arc},
            thread,
            time::Instant,
        };

        use super::super::{Detection, MultiLabels, SECOND_LANE};

        /// One slice of the recording on its way to a channel.
        #[derive(Clone, Copy, Debug)]
        struct Slice {
            /// The first frame of the slice.
            start: usize,
            /// How many frames it holds.
            take: usize,
            /// The audio time the slice ends at.
            end: f64,
        }

        /// What one channel made of the recording.
        struct Outcome {
            /// The channel the thread ran.
            channel: Channel,
            /// Whether the channel could be opened.
            opened: bool,
            /// Why it could not be opened.
            error: Option<String>,
            /// What it reported.
            detections: Vec<Detection>,
            /// What it did with each slice.
            ticks: Vec<TickRecord>,
            /// How long it spent deciding, in milliseconds.
            elapsed_ms: f64,
        }

        /// Feed the recording to every channel at once, one thread each.
        pub fn play(prepared: Prepared, plan: Plan, labels: &MultiLabels) -> Result<Replay> {
            let Prepared {
                root,
                language,
                views,
                frames,
                rate,
                audio_seconds,
                mixes,
                audio,
            } = prepared;

            let mut senders: Vec<(Channel, mpsc::SyncSender<Slice>)> = Vec::new();
            let mut handles = Vec::new();
            for (channel, channel_views) in &audio {
                // A bounded queue: a channel that cannot keep up holds the
                // capture up instead of the capture dropping slices.
                let (sender, receiver) = mpsc::sync_channel::<Slice>(plan.queue_depth.max(1));
                let root = root.clone();
                let language = language.clone();
                let views = Arc::clone(channel_views);
                let mixes = mixes.clone();
                let npc_mode = plan.npc_mode;
                let npc_completion_startup = plan.npc_completion_startup;
                let replay_policy = plan.replay_policy;
                let collect = plan.collect_diagnostics;
                let channel = *channel;
                let handle = thread::spawn(move || {
                    run_channel(
                        channel,
                        &root,
                        &language,
                        rate,
                        views,
                        mixes,
                        npc_mode,
                        npc_completion_startup,
                        replay_policy,
                        collect,
                        receiver,
                    )
                });
                senders.push((channel, sender));
                handles.push(handle);
            }

            // The producer: every slice goes to every channel, and a channel
            // that cannot take it holds the capture up.
            let started = Instant::now();
            let mut live: Vec<bool> = vec![true; senders.len()];
            let step = match plan.interval {
                Some(interval) => ((interval * f64::from(rate)).round() as usize).max(1),
                None => frames.max(1),
            };
            let mut offset = 0usize;
            let mut time = 0.0f64;
            let mut rotation = 0usize;
            while offset < frames {
                let take = step.min(frames - offset);
                let end = time + take as f64 / f64::from(rate);
                let slice = Slice {
                    start: offset,
                    take,
                    end,
                };
                // The channels are served in turn, and the order is rotated:
                // no channel is always the last one to be fed.
                for index in 0..senders.len() {
                    let position = (index + rotation) % senders.len();
                    if !live[position] {
                        continue;
                    }
                    let Some((_, sender)) = senders.get(position) else {
                        continue;
                    };
                    if sender.send(slice).is_err() {
                        // The channel stopped taking slices: it is out of the
                        // run, and it must not hold the capture up.
                        live[position] = false;
                    }
                }
                rotation += 1;
                offset += take;
                time = end;
                super::wait_for(&started, time, plan.pace, plan.speed);
            }
            // The channels are done when their queues run dry.
            drop(senders);

            let mut outcomes: Vec<Outcome> = Vec::new();
            for handle in handles {
                let joined = handle
                    .join()
                    .map_err(|_| "a channel thread panicked".to_string())?;
                outcomes.push(joined?);
            }
            let mut reports: Vec<ChannelReport> = Vec::new();
            for (channel, _) in &audio {
                let outcome = outcomes.iter().find(|outcome| outcome.channel == *channel);
                reports.push(ChannelReport {
                    channel: channel.id().to_string(),
                    opened: outcome.map_or(false, |outcome| outcome.opened),
                    error: outcome.and_then(|outcome| outcome.error.clone()),
                });
            }
            let mut collector = Collector::default();
            for outcome in outcomes {
                collector.detections.extend(outcome.detections);
                collector.observations += outcome.ticks.len() as u64;
                collector.add_elapsed(outcome.channel, outcome.elapsed_ms);
                collector.ticks.extend(outcome.ticks);
            }
            let wall_seconds = started.elapsed().as_secs_f64();
            Ok(super::assemble(
                &plan,
                audio_seconds,
                &views,
                &mixes,
                reports,
                collector,
                wall_seconds,
                labels,
            ))
        }

        /// Run one channel: open it, then take slices out of the queue until
        /// the queue is empty.
        #[allow(clippy::too_many_arguments)]
        fn run_channel(
            channel: Channel,
            root: &Path,
            language: &str,
            rate: u32,
            views: Arc<WavViews>,
            mixes: Vec<Mixed>,
            npc_mode: NpcMode,
            npc_completion_startup: bool,
            replay_policy: ReplayPolicy,
            collect: bool,
            receiver: mpsc::Receiver<Slice>,
        ) -> Result<Outcome> {
            let opened =
                Radio::open_channel(root, language, channel).and_then(|radio| radio.stream(rate));
            let (stream, error) = match opened {
                Ok(stream) => (Some(stream), None),
                Err(error) => (None, Some(error.to_string())),
            };
            let Some(mut stream) = stream else {
                return Ok(Outcome {
                    channel,
                    opened: false,
                    error,
                    detections: Vec::new(),
                    ticks: Vec::new(),
                    elapsed_ms: 0.0,
                });
            };
            // The NPC channel is told how far it may go: the mode is set on
            // the stream that does the recognising.
            if channel == Channel::Npc {
                stream.set_npc_mode(npc_mode);
                stream.set_completion_startup(npc_completion_startup);
            }
            stream.set_offline_replay(replay_policy == ReplayPolicy::Deterministic);
            let name = channel.id().to_string();
            let mut lanes = LaneState::default();
            let mut detections: Vec<Detection> = Vec::new();
            let mut ticks: Vec<TickRecord> = Vec::new();
            let mut elapsed_ms = 0.0;
            for slice in receiver {
                let started = Instant::now();
                let view_list = views.views();
                let chunk: Vec<&[f32]> = view_list
                    .iter()
                    .map(|view| &view[slice.start..slice.start + slice.take])
                    .collect();
                stream.push_views(&chunk, slice.end)?;
                // The same three questions the serial path asks.
                if let Some((audio_id, position)) = stream.locked(slice.end) {
                    let lane = lane_for(&mixes, &lanes, channel, &audio_id, slice.end);
                    // A recording that is heard for the first time while a mix
                    // is playing is the one the mix carried.
                    if let Some(mix) = mix_at(&mixes, channel, slice.end) {
                        if !lanes.seen(channel, &audio_id) {
                            lanes.note_mixed(channel, &mix.lane, &audio_id);
                        }
                    }
                    lanes.remember(channel, &audio_id);
                    detections.push(Detection {
                        channel: name.clone(),
                        lane,
                        audio_id,
                        position,
                        time: slice.end,
                        predicted: false,
                    });
                }
                if let Some((audio_id, position)) = stream.partner_locked(slice.end) {
                    detections.push(Detection {
                        channel: name.clone(),
                        lane: SECOND_LANE.to_string(),
                        audio_id,
                        position,
                        time: slice.end,
                        predicted: false,
                    });
                }
                // A bridge answer is a guess, not a confirmation.
                if let Some(caption) = stream.caption(slice.end) {
                    if caption.predicted {
                        let lane = lane_for(&mixes, &lanes, channel, &caption.audio_id, slice.end);
                        detections.push(Detection {
                            channel: name.clone(),
                            lane,
                            audio_id: caption.audio_id,
                            position: caption.cue.start,
                            time: slice.end,
                            predicted: true,
                        });
                    }
                }
                let decision_ms = started.elapsed().as_secs_f64() * 1000.0;
                elapsed_ms += decision_ms;
                // The diagnostics say what the matcher did with this slice.
                let diagnostics = if collect {
                    Some(super::super::diagnostics::parse(&stream.take_diagnostics()))
                } else {
                    None
                };
                ticks.push(TickRecord {
                    channel: name.clone(),
                    time: slice.end,
                    decision_ms,
                    slice_seconds: slice.take as f64 / f64::from(rate),
                    diagnostics,
                });
            }
            Ok(Outcome {
                channel,
                opened: true,
                error: None,
                detections,
                ticks,
                elapsed_ms,
            })
        }
    }
}

/// The files a benchmark run leaves behind.
///
/// The files are written only when the caller asks for them: an ordinary run
/// must not touch the disk. Every file names the pace the run was played in,
/// because a recording that was played offline does not say how fast the
/// matcher answers a live line.
pub mod artifacts {
    use super::{
        best_instance,
        diagnostics::Line,
        replay::{Concurrency, Replay, TickRecord},
        Detection, MultiLabels, Truth, OFFSET_TOLERANCE,
    };
    use crate::Result;
    use serde::Serialize;
    use std::path::{Path, PathBuf};

    /// The note every artefact carries about its pace.
    ///
    /// An offline run answers the question "was the right recording found",
    /// not the question "how often is a live line recognised in time".
    pub const PACE_NOTE: &str = "offline 结果不代表异步识别率";

    /// The channel the NPC side of the game is on.
    const NPC_CHANNEL: &str = "npc";

    /// The channel the police radio is on.
    const POLICE_CHANNEL: &str = "police_unified";

    /// One line of the comparison file.
    #[derive(Clone, Debug, Serialize)]
    pub struct Row {
        /// The recording the line is about.
        pub sample: String,
        /// The NPC mode the run used.
        pub mode: String,
        /// The pace the run was played in.
        pub pace: String,
        /// The channel that reported the answer.
        pub channel: String,
        /// How loud the interference was, in decibels.
        pub snr_db: Option<f64>,
        /// The recording that was recognised.
        pub top_track: String,
        /// Whether it was the right one.
        pub correct: Option<bool>,
        /// How far off the labelled place was, in seconds.
        pub offset_s: Option<f64>,
        /// How long the channel spent deciding, in milliseconds.
        pub decisions_ms: f64,
        /// Everything else worth saying about the line.
        pub notes: String,
    }

    /// One entry of the NPC masking file.
    #[derive(Clone, Debug, Serialize)]
    pub struct Masking {
        /// The recording the entry is about.
        pub sample: String,
        /// The interference that was folded into the recording.
        pub mix: String,
        /// How loud the interference was, in decibels.
        pub snr_db: Option<f64>,
        /// The NPC mode the run used.
        pub mode: String,
        /// The recording the NPC channel settled on.
        pub candidate_track: Option<String>,
        /// Whether it was the right one.
        pub correct: Option<bool>,
        /// When the right recording was first confirmed, in seconds.
        pub first_correct_confirm_s: Option<f64>,
        /// Why the answer was refused, when it was.
        pub reject_reason: String,
        /// Whether an answer was made up rather than heard.
        pub predicted_generated: bool,
        /// Whether the made-up answer was shown.
        pub predicted_shown: bool,
        /// How long the NPC channel spent deciding, in milliseconds.
        pub elapsed_ms: f64,
    }

    /// The file the masking entries are written into.
    #[derive(Clone, Debug, Serialize)]
    pub struct MaskingFile {
        /// What the pace means for the numbers in the file.
        pub note: String,
        /// The pace the run was played in.
        pub pace: String,
        /// Which run the entries are from.
        pub run: String,
        /// The NPC mode the run used.
        pub mode: String,
        /// The entries.
        pub samples: Vec<Masking>,
    }

    /// One scheduling event on the police channel.
    #[derive(Clone, Debug, Serialize)]
    pub struct Event {
        /// When it happened, in seconds of the recording.
        pub t: f64,
        /// What kind of event it was.
        pub kind: String,
        /// The view it was about, when the diagnostics name one.
        pub view: Option<u16>,
        /// The start of the capture it came from.
        pub capture_start: Option<f64>,
        /// The end of the capture it came from.
        pub capture_end: Option<f64>,
        /// What came of it.
        pub status: String,
        /// How old the capture was when the event happened, in milliseconds.
        pub age_ms: Option<f64>,
        /// Why it came to that.
        pub reason: String,
    }

    /// The file the scheduling events are written into.
    #[derive(Clone, Debug, Serialize)]
    pub struct ScheduleFile {
        /// What the pace means for the numbers in the file.
        pub note: String,
        /// The pace the run was played in.
        pub pace: String,
        /// Which run the events are from.
        pub run: String,
        /// Where the events were read from.
        pub source: String,
        /// The fields the diagnostics do not carry.
        pub missing: String,
        /// The events.
        pub events: Vec<Event>,
    }

    /// Write the artefacts of two runs into a directory.
    ///
    /// The baseline and the run after it are written in the same shape, so
    /// the two files can be read side by side.
    pub fn write(
        dir: &Path,
        wav_path: &Path,
        labels: &MultiLabels,
        baseline: &Replay,
        after: &Replay,
    ) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(dir)?;
        let sample = wav_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| wav_path.display().to_string());
        let before = match baseline.concurrency {
            Concurrency::Serial => "serial-baseline",
            Concurrency::Concurrent => "concurrent-baseline",
        };
        let after_run = match after.concurrency {
            Concurrency::Serial => "serial-after",
            Concurrency::Concurrent => "concurrent-after",
        };
        Ok(vec![
            comparison(
                dir,
                &sample,
                labels,
                &[(before, baseline), (after_run, after)],
            )?,
            masking(
                dir,
                "npc_masking_baseline.json",
                before,
                &sample,
                labels,
                baseline,
            )?,
            masking(
                dir,
                "npc_masking_after.json",
                after_run,
                &sample,
                labels,
                after,
            )?,
            schedule(dir, "police_schedule_before.json", before, baseline)?,
            schedule(dir, "police_schedule_after.json", after_run, after)?,
        ])
    }

    /// Write the comparison file: one line per decision.
    fn comparison(
        dir: &Path,
        sample: &str,
        labels: &MultiLabels,
        runs: &[(&str, &Replay)],
    ) -> Result<PathBuf> {
        let mut csv = String::from(
            "sample,mode,pace,channel,snr_db,top_track,correct,offset_s,decisions_ms,notes\n",
        );
        for (run, replay) in runs {
            let snr = worst_snr(replay);
            for detection in &replay.detections {
                let row = row(sample, replay, detection, snr, labels, run);
                csv.push_str(&to_csv(&[
                    row.sample,
                    row.mode,
                    row.pace,
                    row.channel,
                    row.snr_db
                        .map(|value| format!("{value:.2}"))
                        .unwrap_or_default(),
                    row.top_track,
                    row.correct
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    row.offset_s
                        .map(|value| format!("{value:.3}"))
                        .unwrap_or_default(),
                    format!("{:.3}", row.decisions_ms),
                    row.notes,
                ]));
                csv.push('\n');
            }
        }
        let path = dir.join("recognition_comparison.csv");
        std::fs::write(&path, csv)?;
        Ok(path)
    }

    /// The line of one decision.
    fn row(
        sample: &str,
        replay: &Replay,
        detection: &Detection,
        snr: Option<f64>,
        labels: &MultiLabels,
        run: &str,
    ) -> Row {
        let (correct, offset) = judged(detection, &labels.instances);
        Row {
            sample: sample.to_string(),
            mode: replay.npc_mode.clone(),
            pace: pace_name(replay.pace).to_string(),
            channel: detection.channel.clone(),
            snr_db: snr,
            top_track: detection.audio_id.clone(),
            correct,
            offset_s: offset,
            decisions_ms: decisions_ms(replay, detection),
            notes: format!(
                "run={run};lane={};{};wall_s={:.3}",
                detection.lane,
                if detection.predicted {
                    "predicted"
                } else {
                    "confirmed"
                },
                replay.wall_seconds
            ),
        }
    }

    /// Write the NPC masking file.
    fn masking(
        dir: &Path,
        name: &str,
        run: &str,
        sample: &str,
        labels: &MultiLabels,
        replay: &Replay,
    ) -> Result<PathBuf> {
        let file = MaskingFile {
            note: PACE_NOTE.to_string(),
            pace: pace_name(replay.pace).to_string(),
            run: run.to_string(),
            mode: replay.npc_mode.clone(),
            samples: masking_entries(sample, labels, replay),
        };
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_string_pretty(&file)?)?;
        Ok(path)
    }

    /// The masking entries of one run.
    ///
    /// One entry per interference that was folded into the recording: the
    /// NPC channel saw them all at once, but each of them has its own
    /// loudness.
    fn masking_entries(sample: &str, labels: &MultiLabels, replay: &Replay) -> Vec<Masking> {
        let npc_ticks: Vec<&TickRecord> = replay
            .ticks
            .iter()
            .filter(|tick| tick.channel == NPC_CHANNEL)
            .collect();
        let npc_detections: Vec<&Detection> = replay
            .detections
            .iter()
            .filter(|detection| detection.channel == NPC_CHANNEL)
            .collect();
        let generated: u64 = npc_ticks
            .iter()
            .filter_map(|tick| tick.diagnostics.as_ref())
            .map(|line| line.counter("npc_predicted_generated"))
            .sum();
        let shown: u64 = npc_ticks
            .iter()
            .filter_map(|tick| tick.diagnostics.as_ref())
            .map(|line| line.counter("npc_predicted_shown"))
            .sum();
        let elapsed_ms = replay
            .channel_ms
            .iter()
            .find(|timing| timing.channel == NPC_CHANNEL)
            .map(|timing| timing.elapsed_ms)
            .unwrap_or_else(|| npc_ticks.iter().map(|tick| tick.decision_ms).sum::<f64>());
        let candidate = npc_detections
            .first()
            .map(|detection| detection.audio_id.clone())
            .or_else(|| candidate_from_diagnostics(&npc_ticks));
        let correct = npc_detections
            .first()
            .and_then(|detection| judged(detection, &labels.instances).0);
        let first_correct_confirm_s = npc_detections
            .iter()
            .filter(|detection| !detection.predicted)
            .find(|detection| judged(detection, &labels.instances).0 == Some(true))
            .map(|detection| detection.time);
        let reject_reason = reject_reason(&npc_ticks, npc_detections.is_empty());
        let mixes = mix_entries(replay);
        if mixes.is_empty() {
            return vec![Masking {
                sample: sample.to_string(),
                mix: String::new(),
                snr_db: None,
                mode: replay.npc_mode.clone(),
                candidate_track: candidate.clone(),
                correct,
                first_correct_confirm_s,
                reject_reason: reject_reason.clone(),
                predicted_generated: generated > 0,
                predicted_shown: shown > 0,
                elapsed_ms,
            }];
        }
        mixes
            .into_iter()
            .map(|(mix, snr_db)| Masking {
                sample: sample.to_string(),
                mix,
                snr_db,
                mode: replay.npc_mode.clone(),
                candidate_track: candidate.clone(),
                correct,
                first_correct_confirm_s,
                reject_reason: reject_reason.clone(),
                predicted_generated: generated > 0,
                predicted_shown: shown > 0,
                elapsed_ms,
            })
            .collect()
    }

    /// Write the police schedule file.
    fn schedule(dir: &Path, name: &str, run: &str, replay: &Replay) -> Result<PathBuf> {
        let events = schedule_events(replay);
        let file = ScheduleFile {
            note: PACE_NOTE.to_string(),
            pace: pace_name(replay.pace).to_string(),
            run: run.to_string(),
            source: "the diagnostics of the police channel, one tick at a time".to_string(),
            missing: "the diagnostics carry no view id, no capture window and no capture age; \
                 those fields are null"
                .to_string(),
            events,
        };
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_string_pretty(&file)?)?;
        Ok(path)
    }

    /// The scheduling events of one run.
    fn schedule_events(replay: &Replay) -> Vec<Event> {
        let mut events = Vec::new();
        for tick in replay
            .ticks
            .iter()
            .filter(|tick| tick.channel == POLICE_CHANNEL)
        {
            let Some(line) = tick.diagnostics.as_ref() else {
                continue;
            };
            events.extend(events_of_tick(tick, line));
        }
        events
    }

    /// The events of one tick of the police channel.
    fn events_of_tick(tick: &TickRecord, line: &Line) -> Vec<Event> {
        let mut events = Vec::new();
        fn push(
            events: &mut Vec<Event>,
            tick: &TickRecord,
            kind: &str,
            status: &str,
            reason: String,
        ) {
            events.push(Event {
                t: tick.time,
                kind: kind.to_string(),
                view: None,
                capture_start: None,
                capture_end: None,
                status: status.to_string(),
                age_ms: None,
                reason,
            });
        }
        if line.counter("matched") > 0 {
            push(
                &mut events,
                tick,
                "match",
                "matched",
                line.sample("last_confirm")
                    .or_else(|| line.sample("last_seq"))
                    .or_else(|| line.sample("last"))
                    .unwrap_or_default()
                    .to_string(),
            );
        }
        if line.counter("confirm_failed") > 0 {
            push(
                &mut events,
                tick,
                "confirm_failed",
                "rejected",
                line.sample("last_confirm").unwrap_or_default().to_string(),
            );
        }
        if line.counter("below_votes") > 0 {
            push(
                &mut events,
                tick,
                "below_votes",
                "rejected",
                "the votes were below the threshold".to_string(),
            );
        }
        if line.counter("no_candidate") > 0 {
            push(
                &mut events,
                tick,
                "no_candidate",
                "rejected",
                "no candidate in the window".to_string(),
            );
        }
        if line.counter("residual_requested") > 0 {
            push(
                &mut events,
                tick,
                "residual_request",
                "requested",
                line.sample("last_residual").unwrap_or_default().to_string(),
            );
        }
        if line.counter("seq_live") > 0 {
            push(
                &mut events,
                tick,
                "sequence",
                "live",
                line.sample("last_seq").unwrap_or_default().to_string(),
            );
        }
        if line.counter("windows") > 0 && events.is_empty() {
            push(
                &mut events,
                tick,
                "window",
                "probed",
                format!("{} windows", line.counter("windows")),
            );
        }
        // The age of the capture is only known for the probes.
        let age_ms = match line.counter("ref_ms_last") {
            0 => None,
            value => Some(value as f64),
        };
        for event in &mut events {
            event.age_ms = age_ms;
        }
        events
    }

    /// Whether a decision is the right one, and how far off it was.
    fn judged(detection: &Detection, instances: &[Truth]) -> (Option<bool>, Option<f64>) {
        let Some((index, error)) = best_instance(instances, detection) else {
            return (None, None);
        };
        let instance = &instances[index];
        let correct =
            error <= OFFSET_TOLERANCE && !(detection.predicted && !instance.allow_prediction);
        (Some(correct), Some(error))
    }

    /// How long the channel spent deciding when it reported this decision.
    fn decisions_ms(replay: &Replay, detection: &Detection) -> f64 {
        replay
            .ticks
            .iter()
            .find(|tick| {
                tick.channel == detection.channel && (tick.time - detection.time).abs() < 1e-6
            })
            .map(|tick| tick.decision_ms)
            .unwrap_or(0.0)
    }

    /// The loudness of the loudest interference of a run.
    fn worst_snr(replay: &Replay) -> Option<f64> {
        replay
            .mixes
            .iter()
            .filter_map(|mix| mix.snr_db)
            .fold(None, |worst: Option<f64>, snr| {
                Some(worst.map_or(snr, |worst| worst.min(snr)))
            })
    }

    /// The interferences of a run, with their loudness.
    fn mix_entries(replay: &Replay) -> Vec<(String, Option<f64>)> {
        replay
            .mixes
            .iter()
            .map(|mix| {
                (
                    Path::new(&mix.path)
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| mix.path.clone()),
                    mix.snr_db,
                )
            })
            .collect()
    }

    /// The recording the NPC channel settled on, when it said so itself.
    fn candidate_from_diagnostics(ticks: &[&TickRecord]) -> Option<String> {
        for tick in ticks.iter().rev() {
            let Some(line) = tick.diagnostics.as_ref() else {
                continue;
            };
            for key in ["last_npc", "last_rescue", "last"] {
                let Some(sample) = line.sample(key) else {
                    continue;
                };
                if let Some(track) = track_of(sample) {
                    return Some(track);
                }
            }
        }
        None
    }

    /// The recording a sample names, when it names one.
    fn track_of(sample: &str) -> Option<String> {
        let mut words = sample.split_whitespace();
        while let Some(word) = words.next() {
            if word == "track" {
                let track = words.next()?;
                return Some(track.trim_end_matches(['=', ':']).to_string());
            }
            if let Some(track) = word.strip_prefix("track=") {
                return Some(track.to_string());
            }
            if let Some(track) = word.strip_prefix("top=") {
                return Some(track.to_string());
            }
        }
        None
    }

    /// Why the NPC channel did not answer.
    fn reject_reason(ticks: &[&TickRecord], no_answer: bool) -> String {
        let counters = [
            ("npc_reject_fresh", "rej_fresh"),
            ("npc_reject_span", "rej_span"),
            ("npc_reject_hashes", "rej_hashes"),
            ("npc_reject_ends", "rej_ends"),
            ("npc_reject_coverage", "rej_cov"),
            ("npc_reject_age", "rej_age"),
            ("npc_reject_volume", "rej_vol"),
            ("npc_reject_votes", "rej_votes"),
            ("npc_reject_text_consensus", "rej_text"),
        ];
        let mut totals = Vec::new();
        for (key, name) in counters {
            let total: u64 = ticks
                .iter()
                .filter_map(|tick| tick.diagnostics.as_ref())
                .map(|line| line.counter(key))
                .sum();
            if total > 0 {
                totals.push(format!("{name}={total}"));
            }
        }
        if totals.is_empty() {
            if no_answer {
                return "no candidate".to_string();
            }
            return String::new();
        }
        totals.join(" ")
    }

    /// The name of a pace.
    fn pace_name(pace: super::Pace) -> &'static str {
        match pace {
            super::Pace::Offline => "offline",
            super::Pace::Realtime => "realtime",
        }
    }

    /// One CSV line, with the fields that need it quoted.
    fn to_csv(fields: &[String]) -> String {
        let mut line = String::new();
        for (index, field) in fields.iter().enumerate() {
            if index > 0 {
                line.push(',');
            }
            if field.contains(',') || field.contains('"') || field.contains('\n') {
                line.push('"');
                line.push_str(&field.replace('"', "\"\""));
                line.push('"');
            } else {
                line.push_str(field);
            }
        }
        line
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
    fn a_repeat_confirmation_is_reported_as_duplicate_not_a_new_hit() {
        let instances = vec![truth("a", 1.0, 3.0)];
        let detections = vec![
            Detection::new("radio", MAIN_LANE, "a", 1.0, 2.0),
            Detection::new("radio", MAIN_LANE, "a", 1.2, 2.2),
        ];
        let score = score_truths(&instances, &detections, Coverage::Partial);
        assert_eq!(score.correct, 1);
        assert_eq!(score.duplicate_publish, 1);
        assert_eq!(score.matched, 1);
        assert_eq!(score.detections, 2);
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
                ..Plan::default()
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
                ..Plan::default()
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
                ..Plan::default()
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
                ..Plan::default()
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
                ..Plan::default()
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
                ..Plan::default()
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
            ..Plan::default()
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

    #[test]
    fn a_concurrent_replay_scores_what_the_serial_one_scores() {
        let dir = scratch("concurrent");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let recording = dir.join("fixture.wav");
        let serial = run(&dir, "zh-Hans", &recording, &labels, Plan::default()).unwrap();
        let concurrent = run(
            &dir,
            "zh-Hans",
            &recording,
            &labels,
            Plan {
                concurrency: super::replay::Concurrency::Concurrent,
                queue_depth: 2,
                ..Plan::default()
            },
        )
        .unwrap();
        assert_eq!(serial.concurrency, super::replay::Concurrency::Serial);
        assert_eq!(
            concurrent.concurrency,
            super::replay::Concurrency::Concurrent
        );
        assert_eq!(concurrent.queue_depth, 2);
        assert_eq!(serial.npc_mode, "completion");
        assert_eq!(concurrent.npc_mode, "completion");
        assert_eq!(concurrent.score.correct, serial.score.correct);
        assert_eq!(concurrent.score.detections, serial.score.detections);
        assert_eq!(concurrent.detections.len(), serial.detections.len());
        assert!(concurrent.channels.iter().any(|channel| channel.opened));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_npc_mode_the_plan_names_is_the_one_the_report_records() {
        let dir = scratch("npc-mode");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let recording = dir.join("fixture.wav");
        let report = run(
            &dir,
            "zh-Hans",
            &recording,
            &labels,
            Plan {
                npc_mode: crate::settings::NpcMode::Precision,
                ..Plan::default()
            },
        )
        .unwrap();
        assert_eq!(report.npc_mode, "precision");
        assert!(report.channels.iter().any(|channel| channel.opened));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V7-07：回放策略缺省是 deterministic；显式选 production 时报告如实记录，
    /// 串行与并发两条路径都认。
    #[test]
    fn v7_07_the_replay_policy_is_recorded_by_both_replay_paths() {
        let dir = scratch("replay-policy");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let recording = dir.join("fixture.wav");
        let default = run(&dir, "zh-Hans", &recording, &labels, Plan::default()).unwrap();
        assert_eq!(default.replay_policy, "deterministic");
        assert_eq!(default.speed, 1.0);
        for concurrency in [
            super::replay::Concurrency::Serial,
            super::replay::Concurrency::Concurrent,
        ] {
            let report = run(
                &dir,
                "zh-Hans",
                &recording,
                &labels,
                Plan {
                    replay_policy: super::replay::ReplayPolicy::Production,
                    concurrency,
                    ..Plan::default()
                },
            )
            .unwrap();
            assert_eq!(report.replay_policy, "production");
            assert_eq!(report.concurrency, concurrency);
            assert!(report.channels.iter().any(|channel| channel.opened));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V7-02：补全模式的额外首句探测开关必须被串行与并发两条回放路径一起
    /// 认到，并且原样写进报告；缺省是关。
    #[test]
    fn v7_02_the_completion_startup_switch_is_recorded_by_both_replay_paths() {
        let dir = scratch("npc-completion-startup");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let recording = dir.join("fixture.wav");
        let default = run(&dir, "zh-Hans", &recording, &labels, Plan::default()).unwrap();
        assert!(!default.npc_completion_startup, "缺省必须是关");
        for concurrency in [
            super::replay::Concurrency::Serial,
            super::replay::Concurrency::Concurrent,
        ] {
            let report = run(
                &dir,
                "zh-Hans",
                &recording,
                &labels,
                Plan {
                    npc_completion_startup: true,
                    concurrency,
                    ..Plan::default()
                },
            )
            .unwrap();
            assert!(report.npc_completion_startup, "报告必须记下开关值");
            assert_eq!(report.npc_mode, "completion");
            assert_eq!(report.concurrency, concurrency);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_artifacts_of_two_runs_are_written_in_the_same_shape() {
        let dir = scratch("artifacts");
        write_fixture(&dir, 2, 2.0).unwrap();
        let labels = fixture_labels(&dir);
        let recording = dir.join("fixture.wav");
        let plan = Plan {
            collect_diagnostics: true,
            ..Plan::default()
        };
        let baseline = run(&dir, "zh-Hans", &recording, &labels, plan.clone()).unwrap();
        let after = run(
            &dir,
            "zh-Hans",
            &recording,
            &labels,
            Plan {
                concurrency: super::replay::Concurrency::Concurrent,
                ..plan
            },
        )
        .unwrap();
        let out = dir.join("out");
        let files = super::artifacts::write(&out, &recording, &labels, &baseline, &after).unwrap();
        assert_eq!(files.len(), 5);
        assert!(files.iter().all(|file| file.exists()));
        for name in [
            "npc_masking_baseline.json",
            "npc_masking_after.json",
            "police_schedule_before.json",
            "police_schedule_after.json",
        ] {
            let text = std::fs::read_to_string(out.join(name)).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["note"], super::artifacts::PACE_NOTE, "{name}: {text}");
            assert_eq!(value["pace"], "offline", "{name}: {text}");
            assert!(value["events"].is_array() || value["samples"].is_array());
        }
        let csv = std::fs::read_to_string(out.join("recognition_comparison.csv")).unwrap();
        assert!(csv.starts_with(
            "sample,mode,pace,channel,snr_db,top_track,correct,offset_s,decisions_ms,notes\n"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod diagnostics_tests {
    use super::diagnostics;

    const POLICE: &str =
        "windows 3 queries 9 below_votes 1 no_candidate 2 matched 4 probe_ms last 5 \
        max 6 trimmed 7 best (track 11 with 8 votes) top 9 votes (track 12) query 10 anchors 11 \
        led 12 rej_fresh 13 rej_span 14 view_missing 15 \
        police=windows 3 queries 9 below_votes 1 no_candidate 2 matched 4 probe_ms last 5 max 6 \
        trimmed 7 best (track 11 with 8 votes) top 9 votes (track 12) query 10 anchors 11 led 12 \
        rej_fresh 13 rej_span 14 view_missing 15 no_verify 16 no_waveform 17 no_spectrum 18 \
        over_budget 19 confirm_failed 20 seq live 21 props 22 confirmed 23 continued 24 used 25 \
        hits 26 residual req 27 nom 28 ver 29 rej 30 pub 31 att 32 sup 33 thr 34 que 35 exp 36 \
        ref_ms last 37 max 38 last confirm 11 stage=accepted overlap=0.50s corr=0.91/0.80 \
        decoy=0.10x0.20=0.30 cover=0.70 short=0.10 last seq 12 pos 12.500 seq \
        last residual 13";

    #[test]
    fn the_police_part_has_its_own_max_and_samples() {
        let line = diagnostics::parse(POLICE);
        assert_eq!(line.counter("windows"), 3);
        assert_eq!(line.counter("matched"), 4);
        assert_eq!(line.counter("probe_ms_last"), 5);
        assert_eq!(line.counter("probe_ms_max"), 6);
        assert_eq!(line.counter("best_track"), 11);
        assert_eq!(line.counter("best_votes"), 8);
        assert_eq!(line.counter("top_track"), 12);
        assert_eq!(line.counter("top_votes"), 9);
        assert_eq!(line.counter("no_candidate"), 2);
        assert_eq!(line.counter("below_votes"), 1);
        assert_eq!(line.counter("no_verify"), 16);
        assert_eq!(line.counter("confirm_failed"), 20);
        assert_eq!(line.counter("seq_live"), 21);
        assert_eq!(line.counter("seq_confirmed"), 23);
        assert_eq!(line.counter("residual_requested"), 27);
        assert_eq!(line.counter("ref_ms_last"), 37);
        assert_eq!(line.counter("ref_ms_max"), 38);
        assert_eq!(
            line.sample("last_confirm"),
            Some("11 stage=accepted overlap=0.50s corr=0.91/0.80 decoy=0.10x0.20=0.30 cover=0.70 short=0.10")
        );
        assert_eq!(line.sample("last_seq"), Some("12 pos 12.500 seq"));
        assert_eq!(line.sample("last_residual"), Some("13"));
    }

    #[test]
    fn the_npc_prediction_and_gate_counters_stay_apart() {
        let line = diagnostics::parse(
            "windows 1 queries 2 below_votes 0 no_candidate 0 matched 1 probe_ms last 1 max 2 \
             trimmed 0 best (track 3 with 1 votes) top 2 votes (track 3) query 0 anchors 1 led 0 \
             rej_fresh 0 rej_span 0 view_missing 0 weak 0 consensus 0 witness 0 confirmed 1 \
             npc predicted gen 5 shown 4 corrected 6 challenge 7 event 8 display_suppressed 9 \
             npc_gate nom 10 rej_fresh 11 rej_span 12 rej_hashes 13 rej_ends 14 rej_cov 15 \
             rej_age 16 rej_vol 17 rej_votes 18 rej_text 19 rescue elig 20 att 21 miss_ref 22 \
             decoy 23 align 24 age 25 view 26 ok 27 regular 28 disp 29 dsup 30 exp 31 \
             last rescue track 3 eligible=1 last npc track 3 hashes=1 last 3",
        );
        assert_eq!(line.counter("matched"), 1);
        assert_eq!(line.counter("confirmed"), 1);
        assert_eq!(line.counter("npc_predicted_generated"), 5);
        assert_eq!(line.counter("npc_predicted_shown"), 4);
        assert_eq!(line.counter("npc_predicted_corrected"), 6);
        assert_eq!(line.counter("npc_challenges"), 7);
        assert_eq!(line.counter("npc_challenge_events"), 8);
        assert_eq!(line.counter("npc_predicted_display_suppressed"), 9);
        assert_eq!(line.counter("npc_nominated"), 10);
        assert_eq!(line.counter("npc_reject_fresh"), 11);
        assert_eq!(line.counter("npc_reject_span"), 12);
        assert_eq!(line.counter("npc_reject_hashes"), 13);
        assert_eq!(line.counter("npc_reject_ends"), 14);
        assert_eq!(line.counter("npc_reject_coverage"), 15);
        assert_eq!(line.counter("npc_reject_age"), 16);
        assert_eq!(line.counter("npc_reject_volume"), 17);
        assert_eq!(line.counter("npc_reject_votes"), 18);
        assert_eq!(line.counter("npc_reject_text_consensus"), 19);
        assert_eq!(line.counter("npc_rescue_eligible"), 20);
        assert_eq!(line.counter("npc_rescue_attempted"), 21);
        assert_eq!(line.counter("npc_rescue_missing_reference"), 22);
        assert_eq!(line.counter("npc_rescue_decoy"), 23);
        assert_eq!(line.counter("npc_rescue_alignment"), 24);
        assert_eq!(line.counter("npc_rescue_age"), 25);
        assert_eq!(line.counter("npc_rescue_view_conflict"), 26);
        assert_eq!(line.counter("npc_rescue_accepted"), 27);
        assert_eq!(line.counter("npc_accepted_regular"), 28);
        assert_eq!(line.counter("npc_displayed"), 29);
        assert_eq!(line.counter("npc_display_suppressed"), 30);
        assert_eq!(line.counter("npc_expired"), 31);
        assert_eq!(line.sample("last_rescue"), Some("track 3 eligible=1"));
        assert_eq!(line.sample("last_npc"), Some("track 3 hashes=1"));
        assert_eq!(line.sample("last"), Some("3"));
    }
}

/// Labelled audio manifests for repeatable replay acceptance (V5 E13).
///
/// A manifest describes one recording or a list of recordings together with
/// the truth that was checked by hand or taken from the resource index. The
/// parser accepts the V5 single-sample shape, a JSON array of samples, and
/// `{ "samples": [...] }`; every path is resolved against the manifest file.
/// Parsing never invents scores: a missing recording stays a missing
/// recording and is reported as blocked by the runner.
pub mod manifest {
    use super::{replay, MultiLabels, Truth, OFFSET_TOLERANCE};
    use crate::radio::Channel;
    use serde::{Deserialize, Serialize};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// One labelled truth instance in a manifest sample.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct ManifestTruth {
        #[serde(default)]
        pub channel: String,
        #[serde(default)]
        pub asset_id: String,
        #[serde(default)]
        pub instance: String,
        pub start_s: f64,
        pub end_s: f64,
        #[serde(default)]
        pub view: String,
        #[serde(default)]
        pub lane: Option<String>,
        #[serde(default)]
        pub reference: f64,
        #[serde(default)]
        pub aliases: Vec<String>,
        #[serde(default = "yes")]
        pub allow_prediction: bool,
    }

    fn yes() -> bool {
        true
    }

    /// A labelled negative stretch where nothing should be reported.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct NegativeInterval {
        #[serde(default)]
        pub channel: String,
        pub start_s: f64,
        pub end_s: f64,
    }

    /// A background recording folded into a channel of the same PCM.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct ManifestMix {
        pub wav: String,
        #[serde(default)]
        pub offset_s: f64,
        #[serde(default = "unity")]
        pub gain: f64,
        #[serde(default)]
        pub channel: Option<String>,
        #[serde(default)]
        pub lane: Option<String>,
    }

    fn unity() -> f64 {
        1.0
    }

    /// One recording and the truth it carries.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct ManifestSample {
        pub sample_id: String,
        pub wav: String,
        #[serde(default)]
        pub rate: Option<u32>,
        #[serde(default)]
        pub channels: Option<u32>,
        #[serde(default)]
        pub channel_mask: Option<u32>,
        #[serde(default)]
        pub snr_db: Option<f64>,
        #[serde(default)]
        pub mix_recipe: Option<String>,
        #[serde(default)]
        pub sha256: Option<String>,
        #[serde(default)]
        pub truth: Vec<ManifestTruth>,
        #[serde(default)]
        pub negative_intervals: Vec<NegativeInterval>,
        #[serde(default)]
        pub label_source: Option<String>,
        #[serde(default)]
        pub split: Option<String>,
        #[serde(default)]
        pub mixes: Vec<ManifestMix>,
        #[serde(default)]
        pub pace: Option<super::Pace>,
        #[serde(default)]
        pub interval: Option<f64>,
        #[serde(default)]
        pub npc_mode: Option<crate::NpcMode>,
        #[serde(default)]
        pub npc_completion_startup: Option<bool>,
        #[serde(default)]
        pub replay_policy: Option<replay::ReplayPolicy>,
        #[serde(default)]
        pub concurrency: Option<replay::Concurrency>,
        #[serde(default)]
        pub queue_depth: Option<usize>,
        #[serde(default)]
        pub tolerance_s: Option<f64>,
    }

    impl ManifestSample {
        /// Resolve the recording path against the manifest directory.
        pub fn wav_path(&self, base: &Path) -> PathBuf {
            resolve(base, &self.wav)
        }

        /// Resolve the mixes against the manifest directory.
        pub fn mixes(&self, base: &Path) -> Vec<replay::Mix> {
            self.mixes
                .iter()
                .map(|mix| replay::Mix {
                    path: resolve(base, &mix.wav),
                    offset: mix.offset_s,
                    gain: mix.gain,
                    channel: mix.channel.clone(),
                    lane: mix.lane.clone(),
                })
                .collect()
        }

        /// Convert manifest truth to the scorer's label file.
        pub fn labels(&self) -> MultiLabels {
            let mut instances: Vec<Truth> = self
                .truth
                .iter()
                .map(|truth| Truth {
                    channel: truth.channel.clone(),
                    lane: truth.lane.clone().unwrap_or_else(|| "main".to_string()),
                    audio_id: truth.asset_id.clone(),
                    occurrence: 1,
                    start: truth.start_s,
                    end: truth.end_s,
                    reference: truth.reference,
                    aliases: truth.aliases.clone(),
                    allow_prediction: truth.allow_prediction,
                    negative: false,
                })
                .collect();
            for interval in &self.negative_intervals {
                instances.push(Truth {
                    channel: interval.channel.clone(),
                    lane: "main".to_string(),
                    audio_id: String::new(),
                    occurrence: 1,
                    start: interval.start_s,
                    end: interval.end_s,
                    reference: 0.0,
                    aliases: Vec::new(),
                    allow_prediction: false,
                    negative: true,
                });
            }
            MultiLabels {
                pace: self.pace,
                interval: self.interval,
                ..MultiLabels::default()
            }
            .tap_instances(instances)
        }
    }

    impl MultiLabels {
        fn tap_instances(mut self, instances: Vec<Truth>) -> Self {
            self.instances = instances;
            self
        }
    }

    fn resolve(base: &Path, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            base.join(path)
        }
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Document {
        Envelope { samples: Vec<ManifestSample> },
        List(Vec<ManifestSample>),
        Single(ManifestSample),
    }

    /// Read and validate a manifest. Paths in the result are still relative
    /// to the manifest file; use [`ManifestSample::wav_path`] to resolve them.
    pub fn read(json: &str) -> Result<Vec<ManifestSample>, String> {
        let samples = match serde_json::from_str::<Document>(json)
            .map_err(|error| format!("manifest JSON: {error}"))?
        {
            Document::Envelope { samples } | Document::List(samples) => samples,
            Document::Single(sample) => vec![sample],
        };
        validate(&samples)?;
        Ok(samples)
    }

    /// Validate sample identities, labels and tolerances.
    pub fn validate(samples: &[ManifestSample]) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        for sample in samples {
            if sample.sample_id.trim().is_empty() {
                return Err("manifest sample has an empty sample_id".into());
            }
            if !ids.insert(sample.sample_id.clone()) {
                return Err(format!(
                    "duplicate manifest sample_id: {}",
                    sample.sample_id
                ));
            }
            if sample.wav.trim().is_empty() {
                return Err(format!("{}: wav path is empty", sample.sample_id));
            }
            if let Some(rate) = sample.rate {
                if rate == 0 {
                    return Err(format!("{}: rate must be positive", sample.sample_id));
                }
            }
            if let Some(channels) = sample.channels {
                if channels == 0 || channels > 32 {
                    return Err(format!("{}: channels out of range", sample.sample_id));
                }
            }
            if let Some(hash) = &sample.sha256 {
                if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!(
                        "{}: sha256 must be 64 hexadecimal characters",
                        sample.sample_id
                    ));
                }
            }
            if let Some(snr) = sample.snr_db {
                if !snr.is_finite() {
                    return Err(format!("{}: snr_db is not finite", sample.sample_id));
                }
            }
            if let Some(tolerance) = sample.tolerance_s {
                if (tolerance - OFFSET_TOLERANCE).abs() >= 1e-9 {
                    return Err(format!(
                        "{}: tolerance_s={tolerance} does not match the scorer's fixed {OFFSET_TOLERANCE}s",
                        sample.sample_id
                    ));
                }
            }
            if let Some(interval) = sample.interval {
                if !(interval > 0.0 && interval.is_finite()) {
                    return Err(format!("{}: interval must be positive", sample.sample_id));
                }
            }
            if let Some(depth) = sample.queue_depth {
                if depth == 0 {
                    return Err(format!(
                        "{}: queue_depth must be positive",
                        sample.sample_id
                    ));
                }
            }
            for mix in &sample.mixes {
                if mix.wav.trim().is_empty() {
                    return Err(format!("{}: mix wav path is empty", sample.sample_id));
                }
                if let Some(channel) = &mix.channel {
                    if replay::channel_by_name(channel).is_none() {
                        return Err(format!(
                            "{}: unknown mix channel {channel}",
                            sample.sample_id
                        ));
                    }
                }
                if let Some(lane) = &mix.lane {
                    if !matches!(lane.as_str(), "main" | "second") {
                        return Err(format!("{}: unknown mix lane {lane}", sample.sample_id));
                    }
                }
                if !mix.gain.is_finite() {
                    return Err(format!("{}: mix gain is not finite", sample.sample_id));
                }
            }
            for truth in &sample.truth {
                if truth.asset_id.trim().is_empty() {
                    return Err(format!("{}: truth asset_id is empty", sample.sample_id));
                }
                if !truth.channel.is_empty() {
                    if let Some(channel) = replay::channel_by_name(&truth.channel) {
                        let _ = channel;
                    } else {
                        return Err(format!(
                            "{}: unknown truth channel {}",
                            sample.sample_id, truth.channel
                        ));
                    }
                }
                if !(truth.start_s.is_finite()
                    && truth.end_s.is_finite()
                    && truth.start_s >= 0.0
                    && truth.start_s < truth.end_s)
                {
                    return Err(format!(
                        "{}: truth {} has an invalid interval",
                        sample.sample_id, truth.asset_id
                    ));
                }
                if !truth.view.is_empty()
                    && !matches!(
                        truth.view.as_str(),
                        "L" | "R" | "C" | "mono" | "left" | "right"
                    )
                {
                    return Err(format!(
                        "{}: unknown truth view {}",
                        sample.sample_id, truth.view
                    ));
                }
            }
            for interval in &sample.negative_intervals {
                if !(interval.start_s.is_finite()
                    && interval.end_s.is_finite()
                    && interval.start_s >= 0.0
                    && interval.start_s < interval.end_s)
                {
                    return Err(format!(
                        "{}: negative interval is invalid",
                        sample.sample_id
                    ));
                }
            }
        }
        Ok(())
    }

    /// SHA-256 of a file, as lowercase hexadecimal.
    pub fn sha256_file(path: &Path) -> Result<String, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(sha256_bytes(&bytes))
    }

    /// SHA-256 of bytes, as lowercase hexadecimal.
    pub fn sha256_bytes(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Check that a truth channel name is one the radio knows.
    pub fn channel(name: &str) -> Option<Channel> {
        if name.is_empty() {
            None
        } else {
            replay::channel_by_name(name)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sample() -> &'static str {
            r#"{
              "sample_id":"npc_mix_001",
              "wav":"audio/npc_mix_001.wav",
              "rate":48000,
              "channels":2,
              "channel_mask":3,
              "snr_db":0,
              "mix_recipe":"npc+music",
              "sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
              "truth":[{"channel":"npc","asset_id":"real_id","instance":"i1","start_s":1.0,"end_s":2.8,"view":"L"}],
              "negative_intervals":[{"channel":"npc","start_s":5.0,"end_s":8.0}],
              "label_source":"resource index and manual check",
              "split":"holdout",
              "mixes":[{"wav":"audio/music.wav","offset_s":0.0,"gain":0.5,"channel":"npc","lane":"second"}]
            }"#
        }

        #[test]
        fn reads_the_v5_single_sample_manifest() {
            let samples = read(sample()).unwrap();
            assert_eq!(samples.len(), 1);
            assert_eq!(samples[0].sample_id, "npc_mix_001");
            assert_eq!(samples[0].truth[0].asset_id, "real_id");
            assert_eq!(samples[0].truth[0].view, "L");
            assert_eq!(samples[0].snr_db, Some(0.0));
            let labels = samples[0].labels();
            assert_eq!(labels.instances.len(), 2);
            assert!(labels.instances[1].negative);
            let mixes = samples[0].mixes(Path::new("/tmp/manifest"));
            assert_eq!(mixes.len(), 1);
            assert_eq!(
                mixes[0].path,
                PathBuf::from("/tmp/manifest/audio/music.wav")
            );
            assert_eq!(mixes[0].gain, 0.5);
        }

        #[test]
        fn accepts_an_envelope_and_rejects_duplicate_ids_or_bad_tolerances() {
            let envelope = format!(r#"{{"samples":[{}, {}]}}"#, sample(), sample());
            assert!(read(&envelope).unwrap_err().contains("duplicate"));
            let bad = sample().replace(
                "\"split\":\"holdout\"",
                "\"split\":\"holdout\",\"tolerance_s\":0.5",
            );
            assert!(read(&bad).unwrap_err().contains("tolerance_s"));
            let no_truth = r#"{"sample_id":"x","wav":"a.wav","truth":[{"channel":"npc","asset_id":"","start_s":0.0,"end_s":1.0}]}"#;
            assert!(read(no_truth).unwrap_err().contains("asset_id"));
            let bad_hash = sample().replace(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "not-a-hash",
            );
            assert!(read(&bad_hash).unwrap_err().contains("sha256"));
        }

        #[test]
        fn hashes_bytes_stably() {
            assert_eq!(
                sha256_bytes(b"abc"),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
        }
    }
}
