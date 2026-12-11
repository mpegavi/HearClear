use hearclear::{
    benchmark::{score_at, Labels, Outcome, RegionScore},
    hud_layout::{HudLayout, Module},
    radio::Radio,
    wav::Wav,
    Result,
};
use serde::Serialize;
use std::{ffi::OsString, path::Path, process::ExitCode};

fn run() -> Result<()> {
    let usage = "Usage: hearclear-check <GameSub directory> [16-bit PCM WAV] [zh-Hans|zh-Hant]\n       hearclear-check --score <GameSub directory> <WAV> <regions.json> [zh-Hans|zh-Hant]";
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--layout") {
        return inspect_layout(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--score") {
        return score_recording(&args[1..]);
    }
    if !(1..=3).contains(&args.len()) {
        return Err(usage.into());
    }
    let language = args
        .get(2)
        .map_or(Some("zh-Hans"), |value| value.to_str())
        .ok_or(usage)?;
    if !matches!(language, "zh-Hans" | "zh-Hant") {
        return Err(usage.into());
    }
    let radio = Radio::open(Path::new(&args[0]), language)?;
    let Some(wav) = args.get(1) else {
        println!("GameSub radio resources opened successfully ({language})");
        return Ok(());
    };
    let mut wav = Wav::open(Path::new(wav))?;
    let mut stream = radio.stream(wav.rate)?;
    let mut samples = Vec::new();
    let mut cursor = 0u64;
    let mut last = None;
    loop {
        wav.read(&mut samples, (wav.rate / 20).max(1) as usize)?;
        if samples.is_empty() {
            break;
        }
        cursor += samples.len() as u64;
        let time = cursor as f64 / f64::from(wav.rate);
        stream.push(&samples, time)?;
        let caption = stream.caption(time);
        if caption != last {
            println!("{}", serde_json::json!({"time": time, "caption": caption}));
            last = caption;
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Summary {
    audio_seconds: f64,
    regions: usize,
    offset_tolerance_seconds: f64,
    correct: u64,
    wrong: u64,
    wrong_id: u64,
    wrong_timeline: u64,
    false_positive: u64,
    missed: u64,
    precision: Option<f64>,
    /// Wall-clock seconds spent in the replay loop (audio_seconds/wall_seconds = speedup).
    wall_seconds: f64,
    attempted_windows: u64,
    over_budget_windows: u64,
    discovery_submitted: usize,
    discovery_replaced: usize,
    discovery_stale: usize,
    /// Per-region results, in the order they were labelled.
    detail: Vec<RegionScore>,
}

/// Replay a WAV and score the matcher against labelled regions.
///
/// This is the offline check for threshold work: the same recording scored
/// before and after a change shows whether wrong answers went down, rather
/// than whether a single example happened to look better.
fn score_recording(args: &[OsString]) -> Result<()> {
    let usage =
        "Usage: hearclear-check --score <GameSub directory> <WAV> <regions.json> [zh-Hans|zh-Hant]";
    if !(3..=4).contains(&args.len()) {
        return Err(usage.into());
    }
    let text = |value: &OsString| value.to_str().map(str::to_owned).ok_or(usage);
    let root = text(&args[0])?;
    let wav_path = text(&args[1])?;
    let labels_path = text(&args[2])?;
    let language = match args.get(3) {
        Some(value) => text(value)?,
        None => "zh-Hans".into(),
    };
    if !matches!(language.as_str(), "zh-Hans" | "zh-Hant") {
        return Err(usage.into());
    }
    let labels = Labels::read(
        &std::fs::read_to_string(&labels_path)
            .map_err(|error| format!("{labels_path}: {error}"))?,
    )
    .map_err(|error| format!("{labels_path}: {error}"))?;
    // Check the labels against the recording before paying for the resource
    // load: a file that cannot be scored is wrong whatever the resources hold.
    let mut wav = Wav::open(Path::new(&wav_path))?;
    if let Err(error) = labels.check_duration(wav.seconds()) {
        return Err(format!("{wav_path}: {error}").into());
    }
    let radio = Radio::open(Path::new(&root), &language)?;
    let mut stream = radio.stream(wav.rate)?;
    let replay_started = std::time::Instant::now();
    let mut scores = vec![RegionScore::default(); labels.regions.len()];
    let mut samples = Vec::new();
    let mut cursor = 0u64;
    let mut ambiguous_ticks = 0u64;
    loop {
        wav.read(&mut samples, (wav.rate / 20).max(1) as usize)?;
        if samples.is_empty() {
            break;
        }
        cursor += samples.len() as u64;
        let time = cursor as f64 / f64::from(wav.rate);
        stream.push(&samples, time)?;
        let Some(index) = labels.at(time) else {
            continue;
        };
        let locked = stream.locked(time);
        let observed = locked
            .as_ref()
            .map(|(id, position)| (id.as_str(), *position));
        let outcome = score_at(&labels.regions[index], time, observed);
        if outcome == Outcome::Unlabelled && labels.regions[index].ambiguous {
            ambiguous_ticks += 1;
        }
        scores[index].record(outcome);
    }
    let wall_seconds = replay_started.elapsed().as_secs_f64();
    let detail: Vec<RegionScore> = scores;
    let mut total = RegionScore::default();
    for score in &detail {
        total.ticks += score.ticks;
        total.correct += score.correct;
        total.wrong_id += score.wrong_id;
        total.wrong_timeline += score.wrong_timeline;
        total.missed += score.missed;
        total.false_positive += score.false_positive;
    }
    let summary = Summary {
        audio_seconds: cursor as f64 / f64::from(wav.rate),
        regions: labels.regions.len(),
        offset_tolerance_seconds: hearclear::benchmark::OFFSET_TOLERANCE,
        correct: total.correct,
        wrong: total.wrong(),
        wrong_id: total.wrong_id,
        wrong_timeline: total.wrong_timeline,
        false_positive: total.false_positive,
        missed: total.missed,
        precision: total.precision(),
        wall_seconds,
        attempted_windows: stream.attempted_windows(),
        over_budget_windows: stream.over_budget_windows(),
        discovery_submitted: stream.discovery_stats().0,
        discovery_replaced: stream.discovery_stats().1,
        discovery_stale: stream.discovery_stats().2,
        detail,
    };
    println!("{}", serde_json::to_string_pretty(&summary)?);
    if ambiguous_ticks > 0 {
        eprintln!("HearClear: {ambiguous_ticks} ticks inside ambiguous regions were not scored");
    }
    Ok(())
}

fn inspect_layout(args: &[OsString]) -> Result<()> {
    let usage = "Usage: hearclear-check --layout <hud-layout.json> [width height]";
    let size = |value: &OsString| -> Result<u32> {
        value
            .to_str()
            .and_then(|value| value.parse().ok())
            .filter(|&value| value > 0)
            .ok_or_else(|| usage.into())
    };
    let (path, width, height) = match args {
        [path] => (path, 1920, 1080),
        [path, width, height] => (path, size(width)?, size(height)?),
        _ => return Err(usage.into()),
    };
    let layout = HudLayout::read(Path::new(path))?.ok_or("HUD layout file not found")?;
    let placements: Vec<_> = [Module::Dialogue, Module::Npc, Module::Lyrics, Module::PoliceStatus, Module::PoliceRadio]
        .into_iter()
        .map(|module| serde_json::json!({ "module": module, "rect": layout.place(module, width, height) }))
        .collect();
    println!("{}", serde_json::to_string_pretty(&placements)?);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("HearClear: {error}");
            ExitCode::FAILURE
        }
    }
}
