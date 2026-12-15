use hearclear::{
    benchmark::{
        artifacts, manifest,
        replay::{self, Concurrency, Plan, ReplayPolicy},
        score_at, Labels, MultiLabels, Outcome, Pace, RegionScore,
    },
    hud_layout::{HudLayout, Module},
    radio::Radio,
    wav::Wav,
    NpcMode, Result,
};
use serde::Serialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The usage of the tool, shown when the arguments do not fit.
const USAGE: &str = r#"Usage: hearclear-check <GameSub directory> [16-bit PCM WAV] [zh-Hans|zh-Hant]
       hearclear-check --score <GameSub directory> <WAV> <regions.json> [zh-Hans|zh-Hant]
       hearclear-check --score-multi [--pace realtime|offline] [--interval <seconds>] [--single-push] [--speed <x>]
                         [--npc-mode completion|precision] [--npc-completion-startup true|false]
                         [--replay-policy deterministic|production]
                         [--concurrency serial|concurrent] [--concurrent]
                         [--queue-depth <n>] [--artifacts <dir>]
                         [--mix <WAV> [--mix-offset <seconds>] [--mix-gain <x>] [--mix-channel police|npc|music|radio] [--mix-lane main|second]]...
                         <GameSub directory> <WAV> <labels.json> [zh-Hans|zh-Hant]
       hearclear-check --manifest <manifest.json> [--root <GameSub directory>] [--language zh-Hans|zh-Hant]
                         [--artifacts <dir>] [--pace realtime|offline] [--npc-mode completion|precision]
                         [--npc-completion-startup true|false] [--replay-policy deterministic|production]
                         [--concurrency serial|concurrent] [--queue-depth <n>]
       hearclear-check --layout <hud-layout.json> [width height]
       hearclear-check --fixture <directory> [tracks] [seconds]

--mix folds a second recording into one channel of the replay, the way two
lines share one channel: the recording itself stays the "main" lane of that
channel and the mixed one is the "second" lane, so the label file gives the
two instances on that channel a "lane" of "main" and "second". The
--mix-offset, --mix-gain, --mix-channel and --mix-lane options belong to the
--mix they follow; --mix may be given more than once.

--npc-mode sets the mode the NPC channel runs in: "completion" (the default)
guesses a reply when a window is unrecognised, "precision" shows only lines
backed by a real match. The mode the run used is printed before the report
and recorded in it.

--npc-completion-startup turns the extra first-line probe on for the
"completion" mode: the NPC channel then also runs a short probe every 125 ms
so a line that is spoken first gets a chance to be heard. It costs a little
CPU and a few extra lookups. It is off by default, it is written as an
explicit "true" or "false", and the value the run used is recorded in the
report. "precision" ignores it: precision always keeps its own first-line
strategy.

--replay-policy says how the replay answers wall-clock load. "deterministic"
(the default) turns off the live overload back-off so the same input scores
the same way every run; it is for accuracy and logic regressions.
"production" keeps the real load detection, overload back-off, probe pacing
and task TTL — use it for real-time acceptance. Neither policy turns TTL off
or relaxes any acoustic or fact admission rule. The policy the run used is
recorded in the report.

--concurrency sets how the channels consume the recording: "serial" (the
default) feeds one channel after the other on one thread, "concurrent" feeds
every channel at once, each on its own thread with a bounded queue of
--queue-depth slices (default 8). --concurrent is a short way of writing
--concurrency concurrent.

--manifest reads a labelled audio manifest (one sample, a JSON array, or
{"samples": [...]}) and replays every sample through the same four channels
using the production concurrent path. A sample whose audio file is missing
is reported as "blocked" and is never counted as a pass. --root is needed for
samples that can actually run. Sample fields override the command-line
defaults for pace, npc mode, concurrency and queue depth; relative paths are
resolved against the manifest file.

--artifacts <dir> runs the serial baseline and the requested run and writes
the comparison files into <dir>. HEARCLEAR_ARTIFACTS=<dir> does the same;
HEARCLEAR_ARTIFACTS=1 means the "artifacts" directory. Nothing is written
when the caller did not ask for it."#;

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
    if args.first().is_some_and(|arg| arg == "--manifest") {
        return score_manifest(&args);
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
    let artifacts_dir = requested_artifacts(parsed.artifacts);
    // The old shape is the serial one, and stays the default. Artefacts
    // compare a run against the serial baseline, so the run after it is
    // concurrent unless the caller said otherwise.
    let concurrency = parsed.concurrency.unwrap_or(if artifacts_dir.is_some() {
        Concurrency::Concurrent
    } else {
        Concurrency::Serial
    });
    let plan = Plan {
        pace,
        interval,
        speed: parsed.speed,
        mix: parsed.mix,
        concurrency,
        queue_depth: parsed.queue_depth,
        npc_mode: parsed.npc_mode,
        npc_completion_startup: parsed.npc_completion_startup,
        replay_policy: parsed.replay_policy,
        collect_diagnostics: artifacts_dir.is_some(),
    };
    // The mode is part of what the run did, so it is said out loud before
    // the report; the report carries it as well.
    eprintln!(
        "npc mode: {} (completion startup: {}, replay policy: {}, concurrency: {}, queue depth: {})",
        npc_mode_name(plan.npc_mode),
        plan.npc_completion_startup,
        plan.replay_policy.name(),
        concurrency_name(plan.concurrency),
        plan.queue_depth
    );
    let report = run_replay(&root, &language, &wav_path, &labels, plan.clone())?;
    if let Some(dir) = artifacts_dir.as_deref() {
        // The baseline is the current default: completion, serial old path.
        let baseline = Plan {
            concurrency: Concurrency::Serial,
            npc_mode: NpcMode::Completion,
            npc_completion_startup: false,
            replay_policy: ReplayPolicy::Deterministic,
            collect_diagnostics: true,
            ..plan.clone()
        };
        let base = run_replay(&root, &language, &wav_path, &labels, baseline)?;
        let files = artifacts::write(
            Path::new(dir),
            Path::new(&wav_path),
            &labels,
            &base,
            &report,
        )?;
        for file in &files {
            eprintln!("artifacts: {}", file.display());
        }
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// What one manifest sample produced.
#[derive(Serialize)]
struct ManifestSampleResult {
    sample_id: String,
    status: String,
    reason: Option<String>,
    wav: String,
    sha256: Option<String>,
    expected_sha256: Option<String>,
    rate: Option<u32>,
    channels: Option<u32>,
    channel_mask: Option<u32>,
    snr_db: Option<f64>,
    mix_recipe: Option<String>,
    label_source: Option<String>,
    split: Option<String>,
    pace: Option<String>,
    npc_mode: Option<String>,
    npc_completion_startup: Option<bool>,
    replay_policy: Option<String>,
    concurrency: Option<String>,
    score: Option<serde_json::Value>,
    artifact: Option<String>,
}

/// Replay every sample of a labelled manifest and report honestly what could
/// and could not be run (V5 E13).
fn score_manifest(args: &[OsString]) -> Result<()> {
    let usage = USAGE;
    let text = |value: &OsString| -> Result<String> {
        value
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| usage_error(usage))
    };
    let mut manifest_path: Option<String> = None;
    let mut root: Option<String> = None;
    let mut language = "zh-Hans".to_string();
    let mut artifacts_dir: Option<String> = None;
    let mut pace: Option<Pace> = None;
    let mut npc_mode: Option<NpcMode> = None;
    let mut npc_completion_startup: Option<bool> = None;
    let mut replay_policy: Option<ReplayPolicy> = None;
    let mut concurrency: Option<Concurrency> = None;
    let mut queue_depth: Option<usize> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].to_str().ok_or_else(|| usage_error(usage))?;
        let next = || args.get(index + 1).ok_or_else(|| usage_error(usage));
        match arg {
            "--manifest" => {
                manifest_path = Some(text(next()?)?);
                index += 2;
            }
            "--root" => {
                root = Some(text(next()?)?);
                index += 2;
            }
            "--language" => {
                language = text(next()?)?;
                if !matches!(language.as_str(), "zh-Hans" | "zh-Hant") {
                    return Err(usage.into());
                }
                index += 2;
            }
            "--artifacts" => {
                artifacts_dir = Some(text(next()?)?);
                index += 2;
            }
            "--pace" => {
                pace = Some(match text(next()?)?.as_str() {
                    "realtime" | "live" => Pace::Realtime,
                    "offline" | "fast" => Pace::Offline,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            "--npc-mode" => {
                npc_mode = Some(match text(next()?)?.as_str() {
                    "completion" => NpcMode::Completion,
                    "precision" => NpcMode::Precision,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            "--npc-completion-startup" => {
                npc_completion_startup = Some(match text(next()?)?.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            "--replay-policy" => {
                replay_policy = Some(match text(next()?)?.as_str() {
                    "deterministic" => ReplayPolicy::Deterministic,
                    "production" => ReplayPolicy::Production,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            "--concurrency" => {
                concurrency = Some(match text(next()?)?.as_str() {
                    "serial" => Concurrency::Serial,
                    "concurrent" => Concurrency::Concurrent,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            "--concurrent" => {
                concurrency = Some(Concurrency::Concurrent);
                index += 1;
            }
            "--queue-depth" => {
                queue_depth = Some(
                    text(next()?)?
                        .parse::<usize>()
                        .ok()
                        .filter(|&value| value > 0)
                        .ok_or_else(|| usage_error(usage))?,
                );
                index += 2;
            }
            _ => return Err(usage.into()),
        }
    }
    let manifest_path = manifest_path.ok_or_else(|| usage_error(usage))?;
    let artifacts_dir = requested_artifacts(artifacts_dir);
    let manifest_file = Path::new(&manifest_path);
    let json = std::fs::read_to_string(manifest_file)
        .map_err(|error| format!("{manifest_path}: {error}"))?;
    let samples = manifest::read(&json).map_err(|error| format!("{manifest_path}: {error}"))?;
    let base = manifest_file.parent().unwrap_or_else(|| Path::new("."));
    if let Some(dir) = artifacts_dir.as_deref() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{dir}: {error}"))?;
    }

    let mut results = Vec::new();
    for sample in samples {
        let wav_path = sample.wav_path(base);
        let wav_display = wav_path.display().to_string();
        let mut result = ManifestSampleResult {
            sample_id: sample.sample_id.clone(),
            status: "blocked".into(),
            reason: None,
            wav: wav_display.clone(),
            sha256: None,
            expected_sha256: sample.sha256.clone(),
            rate: sample.rate,
            channels: sample.channels,
            channel_mask: sample.channel_mask,
            snr_db: sample.snr_db,
            mix_recipe: sample.mix_recipe.clone(),
            label_source: sample.label_source.clone(),
            split: sample.split.clone(),
            pace: None,
            npc_mode: None,
            npc_completion_startup: None,
            replay_policy: None,
            concurrency: None,
            score: None,
            artifact: None,
        };
        if !wav_path.is_file() {
            result.reason = Some("missing audio file".into());
            results.push(result);
            continue;
        }
        match manifest::sha256_file(&wav_path) {
            Ok(hash) => {
                result.sha256 = Some(hash.clone());
                if let Some(expected) = &sample.sha256 {
                    if !expected.eq_ignore_ascii_case(&hash) {
                        result.status = "failed".into();
                        result.reason = Some("sha256 mismatch".into());
                        results.push(result);
                        continue;
                    }
                }
            }
            Err(error) => {
                result.status = "failed".into();
                result.reason = Some(error);
                results.push(result);
                continue;
            }
        }
        let Some(root) = root.as_deref() else {
            result.reason = Some("no --root resource directory was given".into());
            results.push(result);
            continue;
        };
        let labels = sample.labels();
        if let Err(error) = labels.validate() {
            result.status = "failed".into();
            result.reason = Some(error.to_string());
            results.push(result);
            continue;
        }
        let plan = Plan {
            pace: sample.pace.or(pace).unwrap_or_default(),
            interval: sample.interval.or(Some(replay::DEFAULT_INTERVAL)),
            speed: 1.0,
            mix: sample.mixes(base),
            concurrency: sample
                .concurrency
                .or(concurrency)
                .unwrap_or(Concurrency::Concurrent),
            queue_depth: sample
                .queue_depth
                .or(queue_depth)
                .unwrap_or(replay::DEFAULT_QUEUE_DEPTH),
            npc_mode: sample.npc_mode.or(npc_mode).unwrap_or_default(),
            npc_completion_startup: sample
                .npc_completion_startup
                .or(npc_completion_startup)
                .unwrap_or(false),
            replay_policy: sample.replay_policy.or(replay_policy).unwrap_or_default(),
            collect_diagnostics: artifacts_dir.is_some(),
        };
        result.pace = Some(
            match plan.pace {
                Pace::Realtime => "realtime",
                Pace::Offline => "offline",
            }
            .into(),
        );
        result.npc_mode = Some(npc_mode_name(plan.npc_mode).into());
        result.npc_completion_startup = Some(plan.npc_completion_startup);
        result.replay_policy = Some(plan.replay_policy.name().into());
        result.concurrency = Some(concurrency_name(plan.concurrency).into());
        match replay::replay(Path::new(root), &language, &wav_path, &labels, plan) {
            Ok(report) => {
                result.score = Some(serde_json::to_value(&report.score)?);
                if let Some(dir) = artifacts_dir.as_deref() {
                    let artifact = PathBuf::from(dir).join(format!("{}.json", sample.sample_id));
                    std::fs::write(&artifact, serde_json::to_string_pretty(&report)?)
                        .map_err(|error| format!("{}: {error}", artifact.display()))?;
                    result.artifact = Some(artifact.display().to_string());
                }
                // A replay that ran but produced no opening channel is still
                // a real run; the per-channel report stays in the artifact.
                if report.channels.iter().any(|channel| channel.opened) {
                    result.status = "ran".into();
                } else {
                    result.status = "failed".into();
                    result.reason = Some("no channel could be opened".into());
                }
            }
            Err(error) => {
                result.status = "failed".into();
                result.reason = Some(error.to_string());
            }
        }
        results.push(result);
    }

    if let Some(dir) = artifacts_dir.as_deref() {
        let jsonl = PathBuf::from(dir).join("v5_manifest_results.jsonl");
        let mut lines = String::new();
        for result in &results {
            lines.push_str(&serde_json::to_string(result)?);
            lines.push('\n');
        }
        std::fs::write(&jsonl, lines).map_err(|error| format!("{}: {error}", jsonl.display()))?;
        let csv = PathBuf::from(dir).join("v5_recognition_comparison.csv");
        let mut out = String::from(
            "sample_id,status,pace,npc_mode,npc_completion_startup,replay_policy,concurrency,correct,matched,truths,missed,wrong_id,wrong_timeline,false_positive,negative_violations,duplicate_publish,reason\n",
        );
        for result in &results {
            let score = result.score.as_ref();
            let field = |name: &str| -> String {
                score
                    .and_then(|value| value.get(name))
                    .and_then(|value| value.as_u64())
                    .map_or_else(String::new, |value| value.to_string())
            };
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                result.sample_id,
                result.status,
                result.pace.as_deref().unwrap_or(""),
                result.npc_mode.as_deref().unwrap_or(""),
                result
                    .npc_completion_startup
                    .map(|value| if value { "true" } else { "false" })
                    .unwrap_or(""),
                result.replay_policy.as_deref().unwrap_or(""),
                result.concurrency.as_deref().unwrap_or(""),
                field("correct"),
                field("matched"),
                field("truths"),
                field("missed"),
                field("wrong_id"),
                field("wrong_timeline"),
                field("false_positive"),
                field("negative_violations"),
                field("duplicate_publish"),
                result.reason.as_deref().unwrap_or("").replace(',', ";"),
            ));
        }
        std::fs::write(&csv, out).map_err(|error| format!("{}: {error}", csv.display()))?;
        let manifest_out = PathBuf::from(dir).join("audio_manifest.json");
        let summary = serde_json::json!({
            "manifest": manifest_path,
            "samples": results,
            "scorer_tolerance_s": hearclear::benchmark::OFFSET_TOLERANCE,
            "notes": "ran = replay completed; blocked/failed are not passes; missing labelled audio stays blocked",
        });
        std::fs::write(&manifest_out, serde_json::to_string_pretty(&summary)?)
            .map_err(|error| format!("{}: {error}", manifest_out.display()))?;
        eprintln!(
            "artifacts: {} {} {}",
            jsonl.display(),
            csv.display(),
            manifest_out.display()
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "manifest": manifest_path,
            "samples": results,
        }))?
    );
    let blocked = results
        .iter()
        .filter(|result| result.status != "ran")
        .count();
    if blocked > 0 {
        return Err(format!(
            "{blocked} of {} manifest samples did not run; see status in the report",
            results.len()
        )
        .into());
    }
    Ok(())
}

/// Replay one run, refusing a run that opened no channel at all.
fn run_replay(
    root: &str,
    language: &str,
    wav_path: &str,
    labels: &MultiLabels,
    plan: Plan,
) -> Result<replay::Replay> {
    let report = replay::replay(Path::new(root), language, Path::new(wav_path), labels, plan)?;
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
    Ok(report)
}

/// Where the artefacts go, when the caller asked for them.
///
/// The caller asks on the command line with `--artifacts <dir>`, or in the
/// environment with `HEARCLEAR_ARTIFACTS=<dir>`; `HEARCLEAR_ARTIFACTS=1`
/// means the `artifacts` directory under the current one. `None` means the
/// caller did not ask, and nothing is written.
fn requested_artifacts(cli: Option<String>) -> Option<String> {
    if cli.is_some() {
        return cli;
    }
    let value = std::env::var("HEARCLEAR_ARTIFACTS").ok()?;
    let value = value.trim();
    if value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false") {
        return None;
    }
    if value == "1" {
        Some("artifacts".to_string())
    } else {
        Some(value.to_string())
    }
}

/// The name of the NPC mode, as the caller writes it.
fn npc_mode_name(mode: NpcMode) -> &'static str {
    match mode {
        NpcMode::Completion => "completion",
        NpcMode::Precision => "precision",
    }
}

/// The name of the concurrency, as the caller writes it.
fn concurrency_name(concurrency: Concurrency) -> &'static str {
    match concurrency {
        Concurrency::Serial => "serial",
        Concurrency::Concurrent => "concurrent",
    }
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
    /// How the channels consume the recording. `None` means the default:
    /// serial, or concurrent when artefacts were asked for.
    concurrency: Option<Concurrency>,
    /// How many slices may wait for a channel in the concurrent pace.
    queue_depth: usize,
    /// The mode the NPC channel runs in.
    npc_mode: NpcMode,
    /// Whether the completion mode also runs the extra first-line probe.
    npc_completion_startup: bool,
    /// How the replay responds to wall-clock load (V7-07).
    replay_policy: ReplayPolicy,
    /// Where the artefacts are written, when the caller asked for them.
    artifacts: Option<String>,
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
        concurrency: None,
        queue_depth: replay::DEFAULT_QUEUE_DEPTH,
        npc_mode: NpcMode::default(),
        npc_completion_startup: false,
        replay_policy: ReplayPolicy::default(),
        artifacts: None,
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
            Some("--npc-mode") => {
                parsed.npc_mode = match next().and_then(|value| value.to_str()) {
                    Some("completion") => NpcMode::Completion,
                    Some("precision") => NpcMode::Precision,
                    _ => return Err(usage.into()),
                };
                index += 2;
            }
            Some("--npc-completion-startup") => {
                parsed.npc_completion_startup = match next().and_then(|value| value.to_str()) {
                    Some("true") => true,
                    Some("false") => false,
                    _ => return Err(usage.into()),
                };
                index += 2;
            }
            Some("--replay-policy") => {
                parsed.replay_policy = match next().and_then(|value| value.to_str()) {
                    Some("deterministic") => ReplayPolicy::Deterministic,
                    Some("production") => ReplayPolicy::Production,
                    _ => return Err(usage.into()),
                };
                index += 2;
            }
            Some("--concurrency") => {
                parsed.concurrency = Some(match next().and_then(|value| value.to_str()) {
                    Some("serial") => Concurrency::Serial,
                    Some("concurrent") => Concurrency::Concurrent,
                    _ => return Err(usage.into()),
                });
                index += 2;
            }
            Some("--concurrent") => {
                parsed.concurrency = Some(Concurrency::Concurrent);
                index += 1;
            }
            Some("--queue-depth") => {
                parsed.queue_depth = next()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|&value| value > 0)
                    .ok_or(usage)?;
                index += 2;
            }
            Some("--artifacts") => {
                parsed.artifacts = Some(text(next().ok_or_else(|| usage_error(usage))?)?);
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

    /// V7-02：`--npc-completion-startup` 必须显式写 true|false，缺省是关，
    /// 写错的值直接拒绝，不猜。
    #[test]
    fn v7_02_npc_completion_startup_is_explicit_and_defaults_off() {
        let default = parse_multi_args(&args(&["root", "recording.wav", "labels.json"])).unwrap();
        assert!(!default.npc_completion_startup);

        let on = parse_multi_args(&args(&[
            "--npc-completion-startup",
            "true",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert!(on.npc_completion_startup);

        let off = parse_multi_args(&args(&[
            "--npc-completion-startup",
            "false",
            "--npc-mode",
            "precision",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert!(!off.npc_completion_startup);
        assert_eq!(off.npc_mode, NpcMode::Precision);

        for bad in ["1", "yes", "TRUE", ""] {
            assert!(
                parse_multi_args(&args(&[
                    "--npc-completion-startup",
                    bad,
                    "root",
                    "recording.wav",
                    "labels.json",
                ]))
                .is_err(),
                "value {bad:?} must be refused"
            );
        }
    }

    /// V7-07：`--replay-policy` 缺省是 deterministic（可复现），production 必须
    /// 显式写出，写错的值直接拒绝。
    #[test]
    fn v7_07_replay_policy_defaults_to_deterministic_and_rejects_typos() {
        let default = parse_multi_args(&args(&["root", "recording.wav", "labels.json"])).unwrap();
        assert_eq!(default.replay_policy, ReplayPolicy::Deterministic);

        let production = parse_multi_args(&args(&[
            "--replay-policy",
            "production",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert_eq!(production.replay_policy, ReplayPolicy::Production);

        let deterministic = parse_multi_args(&args(&[
            "--replay-policy",
            "deterministic",
            "root",
            "recording.wav",
            "labels.json",
        ]))
        .unwrap();
        assert_eq!(deterministic.replay_policy, ReplayPolicy::Deterministic);

        for bad in ["live", "Production", "prod", ""] {
            assert!(
                parse_multi_args(&args(&[
                    "--replay-policy",
                    bad,
                    "root",
                    "recording.wav",
                    "labels.json",
                ]))
                .is_err(),
                "value {bad:?} must be refused"
            );
        }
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
