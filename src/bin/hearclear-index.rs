//! Offline builder for the rolling-session index.
//!
//! Mirrors upstream `scripts/gamesub/build_stream_police.py`: the runtime only
//! ever memory-maps the finished index, never the source banks. Run once per
//! pack after `resource_prepare` has laid the pack down.
//!
//! Usage:
//!   hearclear-index <pack directory> [--language zh-Hans] [--limit N] [--force]

use hearclear::builder::build_pack_stream_index;
use std::{ffi::OsString, path::Path, process::ExitCode, time::Instant};

fn run() -> Result<(), String> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return Err(
            "Usage: hearclear-index <pack directory> [--language zh-Hans] [--limit N] [--force]"
                .into(),
        );
    }
    let root = Path::new(&args.remove(0)).to_path_buf();
    let mut language = "zh-Hans".to_string();
    let mut limit: Option<usize> = None;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].to_str() {
            Some("--language") => {
                index += 1;
                language = args
                    .get(index)
                    .and_then(|value| value.to_str())
                    .ok_or("--language needs a value")?
                    .to_string();
            }
            Some("--limit") => {
                index += 1;
                limit = Some(
                    args.get(index)
                        .and_then(|value| value.to_str())
                        .ok_or("--limit needs a number")?
                        .parse()
                        .map_err(|_| "--limit needs a number")?,
                );
            }
            Some("--force") => force = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
        index += 1;
    }

    let output = root.join("stream-index.bin");
    if output.exists() && !force {
        return Err(format!(
            "{} already exists (pass --force to rebuild)",
            output.display()
        ));
    }
    let started = Instant::now();
    let mut last = Instant::now();
    let result = build_pack_stream_index(&root, &language, limit, &mut |done, total| {
        if last.elapsed().as_secs() >= 10 {
            last = Instant::now();
            let elapsed = started.elapsed().as_secs_f64();
            let rate = if done == 0 {
                0.0
            } else {
                done as f64 / elapsed
            };
            let eta = if rate > 0.0 {
                (total - done) as f64 / rate
            } else {
                0.0
            };
            println!(
                "{done}/{total} tracks, {:.0} tracks/s, elapsed {:.0}s, eta {:.0}s",
                rate, elapsed, eta
            );
        }
    });
    let stats = result.map_err(|error| error.to_string())?;
    println!(
        "{} tracks, {} rows, {} bytes ({:.2} GB), {} anchor bits, {:.1} s",
        stats.tracks,
        stats.rows,
        stats.bytes,
        stats.bytes as f64 / 1e9,
        stats.anchor_bits,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
