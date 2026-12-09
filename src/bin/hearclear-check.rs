use hearclear::{
    hud_layout::{HudLayout, Module},
    radio::Radio,
    wav::Wav,
    Result,
};
use std::{ffi::OsString, path::Path, process::ExitCode};

fn run() -> Result<()> {
    let usage = "Usage: hearclear-check <GameSub directory> [16-bit PCM WAV] [zh-Hans|zh-Hant]";
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--layout") {
        return inspect_layout(&args[1..]);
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
