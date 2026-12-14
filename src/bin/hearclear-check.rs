use hearclear::{
    benchmark::{
        replay::{self, Plan},
        score_at, Labels, MultiLabels, Outcome, Pace, RegionScore,
    },
    hud_layout::{HudLayout, Module},
    radio::Radio,
    wav::Wav,
    Result,
};
use serde::Serialize;
use std::{ffi::OsString, path::Path, process::ExitCode};

fn run() -> Result<()> {
    let usage = "Usage: hearclear-check <GameSub directory> [16-bit PCM WAV] [zh-Hans|zh-Hant]\n       hearclear-check --score <GameSub directory> <WAV> <regions.json> [zh-Hans|zh-Hant]\n       hearclear-check --score-multi [--pace realtime|offline] [--interval <seconds>] [--single-push] [--speed <x>] <GameSub directory> <WAV> <labels.json> [zh-Hans|zh-Hant]";
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--layout") {
        return inspect_layout(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--score") {
        return score_recording(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--score-multi") {
        return score_multi_recording(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--fixture") {
        return make_fixture(&args[1..]);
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

/// Replay a WAV through the four channels on one clock and score what each
/// channel reported against labelled instances.
///
/// Unlike `--score`, which asks a per-tick question about one region, this
/// scores a whole session: the same recording can start again later, two
/// lanes can carry it at once, and a stretch of silence is a label too.
fn score_multi_recording(args: &[OsString]) -> Result<()> {
    let usage = "Usage: hearclear-check --score-multi [--pace realtime|offline] [--interval <seconds>] [--single-push] [--speed <x>] <GameSub directory> <WAV> <labels.json> [zh-Hans|zh-Hant]";
    let text = |value: &OsString| -> Result<String> {
        value
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| usage.into())
    };
    let mut pace: Option<Pace> = None;
    let mut interval: Option<f64> = None;
    let mut single_push = false;
    let mut speed = 1.0f64;
    let mut positional: Vec<&OsString> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let next = || args.get(index + 1);
        match arg.to_str() {
            Some("--pace") => {
                pace = Some(match next().and_then(|value| value.to_str()) {
                    Some("realtime") | Some("live") => Pace::Realtime,
                    Some("offline") | Some("fast") => Pace::Offline,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            Some("--interval") => {
                interval = Some(
                    next()
                        .and_then(|value| value.to_str())
                        .and_then(|value| value.parse::<f64>().ok())
                        .filter(|&value| value > 0.0)
                        .ok_or(usage)?,
                );
                index += 2;
            }
            Some("--single-push") => {
                single_push = true;
                index += 1;
            }
            Some("--speed") => {
                speed = next()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|&value| value > 0.0)
                    .ok_or(usage)?;
                index += 2;
            }
            _ => {
                positional.push(arg);
                index += 1;
            }
        }
    }
    if !(3..=4).contains(&positional.len()) {
        return Err(usage.into());
    }
    let root = text(positional[0])?;
    let wav_path = text(positional[1])?;
    let labels_path = text(positional[2])?;
    let language = match positional.get(3) {
        Some(value) => text(value)?,
        None => "zh-Hans".into(),
    };
    if !matches!(language.as_str(), "zh-Hans" | "zh-Hant") {
        return Err(usage.into());
    }
    let labels = MultiLabels::read(
        &std::fs::read_to_string(&labels_path)
            .map_err(|error| format!("{labels_path}: {error}"))?,
    )
    .map_err(|error| format!("{labels_path}: {error}"))?;

    let pace = pace.or(labels.pace).unwrap_or_default();
    let interval = if single_push {
        None
    } else {
        Some(
            interval
                .or(labels.interval)
                .unwrap_or(replay::DEFAULT_INTERVAL),
        )
    };
    let plan = Plan {
        pace,
        interval,
        speed,
    };
    let report = replay::replay(
        Path::new(&root),
        &language,
        Path::new(&wav_path),
        &labels,
        plan,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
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
    /// Position error in seconds over ticks that locked the right recording.
    offset_median_seconds: Option<f64>,
    offset_p95_seconds: Option<f64>,
    offset_max_seconds: Option<f64>,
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
    let mut offset_errors: Vec<f64> = Vec::new();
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
        if let Some(error) =
            hearclear::benchmark::offset_error(&labels.regions[index], time, observed)
        {
            offset_errors.push(error);
        }
        if outcome == Outcome::Unlabelled && labels.regions[index].ambiguous {
            ambiguous_ticks += 1;
        }
        scores[index].record(outcome);
    }
    let wall_seconds = replay_started.elapsed().as_secs_f64();
    offset_errors.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let percentile = |q: f64| {
        if offset_errors.is_empty() {
            return None;
        }
        let rank = ((offset_errors.len() - 1) as f64 * q).round() as usize;
        offset_errors.get(rank).copied()
    };
    let offset_median_seconds = percentile(0.5);
    let offset_p95_seconds = percentile(0.95);
    let offset_max_seconds = offset_errors.last().copied();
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
        offset_median_seconds,
        offset_p95_seconds,
        offset_max_seconds,
        detail,
    };
    println!("{}", serde_json::to_string_pretty(&summary)?);
    if ambiguous_ticks > 0 {
        eprintln!("HearClear: {ambiguous_ticks} ticks inside ambiguous regions were not scored");
    }
    Ok(())
}

fn make_fixture(args: &[OsString]) -> Result<()> {
    let usage = "Usage: hearclear-check --fixture <directory> [tracks] [seconds]";
    let number = |value: Option<&OsString>, fallback: f64| -> Result<f64> {
        match value {
            None => Ok(fallback),
            Some(value) => value
                .to_str()
                .and_then(|value| value.parse().ok())
                .filter(|&value: &f64| value > 0.0)
                .ok_or_else(|| usage.into()),
        }
    };
    let (dir, count, seconds) = match args {
        [dir] => (dir, 4usize, 3.0),
        [dir, count] => (dir, number(Some(count), 4.0)? as usize, 3.0),
        [dir, count, seconds] => (
            dir,
            number(Some(count), 4.0)? as usize,
            number(Some(seconds), 3.0)?,
        ),
        _ => return Err(usage.into()),
    };
    let dir = hearclear::builder::write_fixture(Path::new(dir), count, seconds)?;
    println!(
        "{}",
        serde_json::json!({
            "fixture": dir.display().to_string(),
            "wav": dir.join("fixture.wav").display().to_string(),
            "labels": dir.join("labels.json").display().to_string(),
            "score": format!(
                "hearclear-check --score {} {} {}",
                dir.display(),
                dir.join("fixture.wav").display(),
                dir.join("labels.json").display()
            )
        })
    );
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
