//! Local reproduction of `install_database` for the real music archive.
//! Skipped unless `HEARCLEAR_MUSIC_PACK` names a downloaded
//! `LocalizationPlus-Database-Music-*.zip`.
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use hearclear::radio::{Channel, Radio};
use zip::ZipArchive;

const FILES: [&str; 8] = [
    "engine.json",
    "postings.counts.npy",
    "postings.index.json",
    "postings.offsets.npy",
    "postings.packed.npy",
    "subtitles.zh-Hans.sqlite",
    "subtitles.zh-Hant.sqlite",
    "tracks.sqlite",
];

fn extract(zip: &mut ZipArchive<File>, root: &Path, name: &str) -> io::Result<()> {
    let mut entry = zip
        .by_name(&format!("GameSub/{name}"))
        .map_err(|e| io::Error::other(e.to_string()))?;
    let target = root.join(name);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = File::create(target)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let read = entry.read(&mut buf)?;
        if read == 0 {
            break;
        }
        out.write_all(&buf[..read])?;
    }
    Ok(())
}

#[test]
fn the_music_archive_installs_and_validates() {
    let Ok(archive) = std::env::var("HEARCLEAR_MUSIC_PACK") else {
        eprintln!("HEARCLEAR_MUSIC_PACK not set; skipping");
        return;
    };
    let dir: PathBuf = std::env::temp_dir().join(format!("scratch-music-{}", std::process::id()));
    let ready = dir.join("ready");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&ready).unwrap();
    let mut zip = ZipArchive::new(File::open(&archive).unwrap()).unwrap();
    for file in FILES {
        extract(&mut zip, &ready, &format!("music/{file}"))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    drop(zip);
    let entry = serde_json::json!({
        "id": "music",
        "backend": "compact",
        "database": "music/tracks.sqlite",
        "index": "music/postings.index.json",
        "config": "music/engine.json",
        "subtitles": {
            "zh-Hans": "music/subtitles.zh-Hans.sqlite",
            "zh-Hant": "music/subtitles.zh-Hant.sqlite",
            "default": "music/subtitles.zh-Hans.sqlite"
        },
        "distribution_version": "2026.12.7"
    });
    let manifest = serde_json::json!({"version": 1, "resources": [entry]});
    let mut file = File::create(ready.join("resources.json")).unwrap();
    serde_json::to_writer_pretty(&mut file, &manifest).unwrap();
    writeln!(file).unwrap();
    file.sync_all().unwrap();
    drop(file);
    Radio::validate_installed(&ready, "zh-Hans", Channel::Music)
        .unwrap_or_else(|e| panic!("zh-Hans: {e}"));
    Radio::validate_installed(&ready, "zh-Hant", Channel::Music)
        .unwrap_or_else(|e| panic!("zh-Hant: {e}"));
    eprintln!("VALIDATE OK");
    let _ = std::fs::remove_dir_all(&dir);
}
