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

/// The usage of the tool, shown when the arguments do not fit.
const USAGE: &str = r#"Usage: hearclear-check <GameSub directory> [16-bit PCM WAV] [zh-Hans|zh-Hant]
       hearclear-check --score <GameSub directory> <WAV> <regions.json> [zh-Hans|zh-Hant]
       hearclear-check --score-multi [--pace realtime|offline] [--interval <seconds>] [--single-push] [--speed <x>]
                         [--mix <WAV> [--mix-offset <seconds>] [--mix-gain <x>] [--mix-channel police|npc|music|radio] [--mix-lane main|second]]...
                         <GameSub directory> <WAV> <labels.json> [zh-Hans|zh-Hant]
       hearclear-check --layout <hud-layout.json> [width height]
       hearclear-check --fixture <directory> [tracks] [seconds]

--mix folds a second recording into one channel of the replay, the way two
lines share one channel: the recording itself stays the "main" lane of that
channel and the mixed one is the "second" lane, so the label file gives the
two instances on that channel a "lane" of "main" and "second". The
--mix-offset, --mix-gain, --mix-channel and --mix-lane options belong to the
--mix they follow; --mix may be given more than once."#;

fn run() -> Result<()> {
    let usage = USAGE;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args
        .first()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return Ok(());
    }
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
///
/// A `--mix` folds a second recording into one channel, so the same channel
/// carries two lanes at once: the recording itself on the main lane and the
/// mixed one on the second lane. The label file says which is which with the
/// "lane" of the instance.
fn score_multi_recording(args: &[OsString]) -> Result<()> {
    let usage = USAGE;
    let parsed = parse_multi_args(args)?;
    if !(3..=4).contains(&parsed.positional.len()) {
        return Err(usage.into());
    }
    let root = parsed.positional[0].clone();
    let wav_path = parsed.positional[1].clone();
    let labels_path = parsed.positional[2].clone();
    let language = match parsed.positional.get(3) {
        Some(value) => value.clone(),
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

    let pace = parsed.pace.or(labels.pace).unwrap_or_default();
    let interval = if parsed.single_push {
        None
    } else {
        Some(
            parsed
                .interval
                .or(labels.interval)
                .unwrap_or(replay::DEFAULT_INTERVAL),
        )
    };
    let plan = Plan {
        pace,
        interval,
        speed: parsed.speed,
        mix: parsed.mix,
    };
    let report = replay::replay(
        Path::new(&root),
        &language,
        Path::new(&wav_path),
        &labels,
        plan,
    )?;
    if !report.channels.iter().any(|channel| channel.opened) {
        let detail = report
            .channels
            .iter()
            .map(|channel| {
                format!(
                    "{}: {}",
                    channel.channel,
                    channel.error.as_deref().unwrap_or("unknown")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        // The report says what each channel answered, so it is printed before
        // the failure is reported.
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Err(format!("No channel could be opened in {root} ({detail})").into());
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// What `--score-multi` was asked to do.
struct MultiArgs {
    /// The rhythm the caller asked for.
    pace: Option<Pace>,
    /// The slice length the caller asked for.
    interval: Option<f64>,
    /// Whether the whole recording is handed over in one push.
    single_push: bool,
    /// How fast the wall clock runs against the audio.
    speed: f64,
    /// The recordings folded into the channels.
    mix: Vec<replay::Mix>,
    /// The paths that are not options.
    positional: Vec<String>,
}

/// Read the options of `--score-multi`.
///
/// The `--mix-*` options belong to the `--mix` they follow, so `--mix` may be
/// given more than once: one recording folded in per `--mix`.
fn parse_multi_args(args: &[OsString]) -> Result<MultiArgs> {
    let usage = USAGE;
    let text = |value: &OsString| -> Result<String> {
        value
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| usage_error(usage))
    };
    let mut parsed = MultiArgs {
        pace: None,
        interval: None,
        single_push: false,
        speed: 1.0,
        mix: Vec::new(),
        positional: Vec::new(),
    };
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let next = || args.get(index + 1);
        match arg.to_str() {
            Some("--pace") => {
                parsed.pace = Some(match next().and_then(|value| value.to_str()) {
                    Some("realtime") | Some("live") => Pace::Realtime,
                    Some("offline") | Some("fast") => Pace::Offline,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            Some("--interval") => {
                parsed.interval = Some(
                    next()
                        .and_then(|value| value.to_str())
                        .and_then(|value| value.parse::<f64>().ok())
                        .filter(|&value| value > 0.0)
                        .ok_or(usage)?,
                );
                index += 2;
            }
            Some("--single-push") => {
                parsed.single_push = true;
                index += 1;
            }
            Some("--speed") => {
                parsed.speed = next()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|&value| value > 0.0)
                    .ok_or(usage)?;
                index += 2;
            }
            Some("--mix") => {
                let path = text(next().ok_or_else(|| usage_error(usage))?)?;
                parsed.mix.push(replay::Mix {
                    path: path.into(),
                    offset: 0.0,
                    gain: 1.0,
                    channel: None,
                    lane: None,
                });
                index += 2;
            }
            Some("--mix-offset") => {
                let offset = next()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|&value| value >= 0.0)
                    .ok_or_else(|| usage_error(usage))?;
                last_mix(&mut parsed.mix)
                    .ok_or_else(|| usage_error(usage))?
                    .offset = offset;
                index += 2;
            }
            Some("--mix-gain") => {
                let gain = next()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<f64>().ok())
                    .ok_or_else(|| usage_error(usage))?;
                last_mix(&mut parsed.mix)
                    .ok_or_else(|| usage_error(usage))?
                    .gain = gain;
                index += 2;
            }
            Some("--mix-channel") => {
                let name = text(next().ok_or_else(|| usage_error(usage))?)?;
                if replay::channel_by_name(&name).is_none() {
                    return Err(format!("Unknown channel for --mix-channel: {name}").into());
                }
                last_mix(&mut parsed.mix)
                    .ok_or_else(|| usage_error(usage))?
                    .channel = Some(name);
                index += 2;
            }
            Some("--mix-lane") => {
                let lane = text(next().ok_or_else(|| usage_error(usage))?)?;
                if !matches!(lane.as_str(), "main" | "second") {
                    return Err(format!("Unknown lane for --mix-lane: {lane}").into());
                }
                last_mix(&mut parsed.mix)
                    .ok_or_else(|| usage_error(usage))?
                    .lane = Some(lane);
                index += 2;
            }
            _ => {
                parsed.positional.push(text(arg)?);
                index += 1;
            }
        }
    }
    Ok(parsed)
}

/// The mix the `--mix-*` options belong to: the last `--mix` on the command
/// line.
fn last_mix(mixes: &mut [replay::Mix]) -> Option<&mut replay::Mix> {
    mixes.last_mut()
}

/// The usage as an error, for the places where the type has to be named.
fn usage_error(usage: &str) -> Box<dyn std::error::Error + Send + Sync> {
    usage.into()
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
                .ok_or_else(|| usage_error(usage)),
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
            .ok_or_else(|| usage_error(usage))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_mix_options_belong_to_the_mix_they_follow() {
        let parsed = parse_multi_args(&args(&[
            "--mix",
            "one.wav",
            "--mix-offset",
            "1.5",
            "--mix-gain",
            "0.5",
            "--mix-channel",
            "police",
            "--mix",
            "two.wav",
            "--mix-offset",
            "2.5",
            "--mix-lane",
            "main",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert_eq!(parsed.mix.len(), 2);
        assert_eq!(parsed.mix[0].path, PathBuf::from("one.wav"));
        assert_eq!(parsed.mix[0].offset, 1.5);
        assert_eq!(parsed.mix[0].gain, 0.5);
        assert_eq!(parsed.mix[0].channel.as_deref(), Some("police"));
        assert_eq!(parsed.mix[0].lane, None);
        assert_eq!(parsed.mix[1].path, PathBuf::from("two.wav"));
        assert_eq!(parsed.mix[1].offset, 2.5);
        assert_eq!(parsed.mix[1].gain, 1.0);
        assert_eq!(parsed.mix[1].channel, None);
        assert_eq!(parsed.mix[1].lane.as_deref(), Some("main"));
        assert_eq!(
            parsed.positional,
            vec!["root", "recording.wav", "labels.json"]
        );
    }

    #[test]
    fn a_mix_option_without_a_mix_is_refused() {
        assert!(parse_multi_args(&args(&["--mix-offset", "1.0"])).is_err());
        assert!(parse_multi_args(&args(&["--mix-gain", "2.0"])).is_err());
        assert!(parse_multi_args(&args(&["--mix-channel", "radio"])).is_err());
        assert!(parse_multi_args(&args(&["--mix-lane", "second"])).is_err());
    }

    #[test]
    fn an_unknown_channel_or_lane_for_a_mix_is_refused() {
        assert!(parse_multi_args(&args(&["--mix", "one.wav", "--mix-channel", "tv"])).is_err());
        assert!(parse_multi_args(&args(&["--mix", "one.wav", "--mix-lane", "third"])).is_err());
    }

    #[test]
    fn the_pace_and_the_rhythm_are_read() {
        let parsed = parse_multi_args(&args(&[
            "--pace",
            "realtime",
            "--interval",
            "0.5",
            "--speed",
            "4",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert_eq!(parsed.pace, Some(Pace::Realtime));
        assert_eq!(parsed.interval, Some(0.5));
        assert_eq!(parsed.speed, 4.0);
        assert!(!parsed.single_push);

        let parsed = parse_multi_args(&args(&[
            "--single-push",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert!(parsed.single_push);
    }
}
